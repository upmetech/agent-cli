use super::{inputs::Inputs, *};
use regex::Regex;
pub fn path(base: &str, route: &str) -> String {
    let route = route.split('?').next().unwrap();
    let prefix = base
        .split_once("://")
        .map_or(base, |(_, v)| v.split_once('/').map_or("", |(_, p)| p))
        .trim_matches('/');
    let full = if prefix.is_empty()
        || route == format!("/{prefix}")
        || route.starts_with(&format!("/{prefix}/"))
    {
        route.into()
    } else {
        format!("/{prefix}/{}", route.trim_start_matches('/'))
    };
    static PARAM: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"\{[^/{}]+\}|:[a-zA-Z_]\w*").unwrap());
    PARAM.replace_all(&full, "{}").to_string()
}
pub(super) fn document(raw: &str) -> Option<Value> {
    serde_json::from_str(raw)
        .ok()
        .or_else(|| serde_yaml::from_str(raw).ok())
}
fn refs(v: &Value, out: &mut Set<String>) {
    match v {
        Value::Array(a) => {
            for item in a {
                refs(item, out)
            }
        }
        Value::Object(o) => {
            if let Some(r) = v["$ref"].as_str() {
                out.insert(r.to_string());
            }
            for item in o.values() {
                refs(item, out)
            }
        }
        _ => {}
    }
}
pub(super) fn relative(base: &str, file: &str) -> Option<String> {
    let mut p = Path::new(base).parent()?.to_owned();
    for c in Path::new(file).components() {
        match c {
            std::path::Component::Normal(v) => p.push(v),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir if p.pop() => {}
            _ => return None,
        }
    }
    p.to_str().map(String::from)
}
fn dependencies(
    op: &Value,
    file: &str,
    doc: &Value,
    files: &Map<String, String>,
    g: &mut Graph,
) -> Map<String, String> {
    let mut signatures = Map::new();
    let mut pending = Set::new();
    let mut initial = Set::new();
    refs(op, &mut initial);
    pending.extend(initial.into_iter().map(|r| (file.to_owned(), r)));
    while let Some((base, r)) = pending.pop_first() {
        let (path, ptr) = r.split_once('#').unwrap_or((&r, ""));
        let Some(target) = (if path.is_empty() {
            Some(base)
        } else {
            relative(&base, path)
        }) else {
            g.issue("unresolved_ref", file);
            continue;
        };
        let key = format!("{target}#{ptr}");
        if signatures.contains_key(&key) {
            continue;
        }
        if signatures.len() >= 512 {
            g.issue("ref_limit", file);
            break;
        }
        let external;
        let source = if target == file && !doc.is_null() {
            Some(doc)
        } else {
            external = files.get(&target).and_then(|b| document(b));
            external.as_ref()
        };
        if let Some(value) = source.and_then(|s| s.pointer(ptr)) {
            signatures.insert(key, hash(value.to_string()));
            let mut more = Set::new();
            refs(value, &mut more);
            pending.extend(more.into_iter().map(|r| (target.clone(), r)));
        } else {
            g.issue("unresolved_ref", file)
        }
    }
    signatures
}
pub fn cached_routes(
    i: &Inputs,
    raw: &str,
    file: &str,
    files: &Map<String, String>,
    g: &mut Graph,
) -> Vec<Value> {
    // External references invalidate the document on any module change.
    if raw
        .split("$ref")
        .skip(1)
        .any(|s| !s.trim_start_matches(['"', '\'', ' ', ':']).starts_with('#'))
    {
        i.cache.borrow_mut().parsed.insert(file.into());
        return routes(raw, file, files, g);
    }
    let (rows, issues) = i.cache.borrow_mut().memo(file, "routes", || {
        let mut local = Graph::default();
        let rows = routes(raw, file, files, &mut local);
        (rows, local.diagnostics)
    });
    g.diagnostics.extend(issues);
    rows
}
pub fn routes(raw: &str, contract: &str, files: &Map<String, String>, g: &mut Graph) -> Vec<Value> {
    let Some(doc) = document(raw) else {
        g.issue("invalid_contract", contract);
        return vec![];
    };
    let Some(paths) = doc["paths"].as_object() else {
        g.issue("invalid_contract", contract);
        return vec![];
    };
    let mut result = vec![];
    for (route, item) in paths {
        if !route.starts_with('/') {
            continue;
        }
        let mut item = item.clone();
        let mut base = contract.to_string();
        let mut seen = Set::new();
        while let Some(r) = item["$ref"].as_str() {
            if !seen.insert((base.clone(), r.to_owned())) {
                g.issue("cyclic_ref", contract);
                break;
            }
            let (file, pointer) = r.split_once('#').unwrap_or((r, ""));
            if !file.is_empty() {
                let Some(next) = relative(&base, file) else {
                    g.issue("unresolved_ref", contract);
                    break;
                };
                base = next;
            }
            let target = if base == contract {
                doc.pointer(pointer).cloned()
            } else {
                files
                    .get(&base)
                    .and_then(|v| document(v))
                    .and_then(|v| v.pointer(pointer).cloned())
            };
            if let Some(t) = target {
                item = t
            } else {
                g.issue("unresolved_ref", contract);
                break;
            }
        }
        for verb in [
            "get", "post", "delete", "put", "patch", "head", "options", "trace",
        ] {
            let op = &item[verb];
            if !op.is_object() {
                continue;
            }
            let prefixes = [&op["servers"], &item["servers"], &doc["servers"]]
                .into_iter()
                .find_map(Value::as_array);
            let mut patterns = Set::new();
            if let Some(servers) = prefixes {
                for s in servers {
                    if let Some(url) = s["url"].as_str() {
                        patterns.insert(path(url, route));
                    }
                }
            }
            if patterns.is_empty() {
                patterns.insert(path(doc["basePath"].as_str().unwrap_or(""), route));
            }
            if patterns.len() != 1 {
                g.issue("ambiguous", contract);
                continue;
            }
            let pattern = patterns.pop_first().unwrap();
            let method = verb.to_uppercase();
            let name = op["operationId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("{method} {pattern}"));
            let mut references = Set::new();
            refs(op, &mut references);
            let before = g.diagnostics.len();
            let deps = dependencies(
                op,
                &base,
                if base == contract { &doc } else { &Value::Null },
                files,
                g,
            );
            for issue in &mut g.diagnostics[before..] {
                issue["operationName"] = json!(name);
            }
            references.retain(|r| {
                r.starts_with("#/")
                    && !r.contains(['?', '@', ':'])
                    && doc.pointer(&r[1..]).is_some()
            });
            let start = raw
                .lines()
                .position(|l| l.contains(route))
                .unwrap_or_default()
                + 1;
            result.push(
                json!({"route":path("",route),"name":name,"method":method,"path":pattern,"signature":hash(format!("{op}{:?}",deps.values().collect::<Set<_>>())),"refs":references,"line":start}),
            );
        }
    }
    result
}
pub fn repo(i: &Inputs, k: &str) -> Graph {
    let mut g = Graph::default();
    let files = &i.files[k];
    let discovered = discovery::contracts::classify(i, k, &mut g);
    let services = i
        .profile
        .services
        .iter()
        .filter(|s| s.repo == k)
        .chain(&discovered);
    for service in services.clone() {
        let sid = id("service", &[&service.key]);
        g.node(&sid, "Service", json!({"repo":k}));
        for file in &service.contracts {
            let Some(raw) = files.get(file) else { continue };
            let before = g.diagnostics.len();
            let ops = cached_routes(i, raw, file, files, &mut g);
            for issue in &mut g.diagnostics[before..] {
                if let Some(name) = issue["operationName"].as_str() {
                    let key = id("operation", &[&service.key, "http", name]);
                    issue["file"] = json!(file);
                    issue["item"] = json!(key);
                }
            }
            for mut op in ops {
                let key = id(
                    "operation",
                    &[&service.key, "http", op["name"].as_str().unwrap()],
                );
                let proof = i.evidence(&mut g, k, file, op["line"].as_u64().unwrap() as usize);
                op["source"] = json!(proof);
                op["service"] = json!(service.key);
                op["id"] = json!(key);
                if i.profile.discovery.is_some() {
                    let same = |v: &&Value| {
                        v["service"] == service.key
                            && (v["id"] == key
                                || (v["method"] == op["method"] && v["path"] == op["path"]))
                    };
                    if let Some(prev) = g.offers.iter().find(same) {
                        if ["name", "method", "path", "refs", "signature"]
                            .iter()
                            .all(|field| prev[*field] == op[*field])
                        {
                            g.edge(&sid, "EXPOSES", &key, json!({"source":proof}));
                            continue;
                        }
                        g.issue("conflict", &key);
                    }
                }
                g.node(&key, "Operation", op.clone());
                g.offers.push(op);
                g.edge(&sid, "EXPOSES", &key, json!({"source":proof}));
            }
        }
        if let Some(gen_file) = &service.generator
            && let Some(doc) = files.get(gen_file).and_then(|v| document(v))
        {
            for (client, target) in &service.clients {
                let Some(file) = doc["clients"][client].as_str() else {
                    g.issue("unknown_client", client);
                    continue;
                };
                let Some(ref file) = relative(gen_file, file) else {
                    g.issue("invalid_client", gen_file);
                    continue;
                };
                let Some(raw) = files.get(file) else {
                    g.issue("missing_client", file);
                    continue;
                };
                let binding = i.evidence(&mut g, k, gen_file, 1);
                for op in cached_routes(i, raw, file, files, &mut g) {
                    let proof = i.evidence(&mut g, k, file, op["line"].as_u64().unwrap() as usize);
                    g.uses.push(json!({"from":sid,"type":"DECLARES_CLIENT","targetService":target,"method":op["method"],"path":op["path"],"proof":{"source":proof,"binding":binding}}));
                }
            }
        }
    }
    for service in services.clone() {
        if let Some(cfg) = &service.typeorm {
            typeorm::extract(i, service, cfg, &mut g);
        } else {
            typeorm::discover(i, service, &mut g);
        }
    }
    dart::discover(i, k, &mut g);
    for app in i.profile.applications.iter().filter(|a| a.repo == k) {
        super::dart::extract_app(i, app, &mut g);
    }
    if i.profile.discovery.is_some() {
        for d in &mut g.diagnostics {
            d["repo"] = json!(k);
        }
    }
    g
}
pub fn link(i: &Inputs, g: &mut Graph) {
    for missing in &i.issues {
        g.issue("unclassified_or_missing", missing)
    }
    for c in &i.profile.calls {
        let origin = g
            .offers
            .iter()
            .filter(|v| v["id"] == c.from)
            .collect::<Vec<_>>();
        let [caller] = origin.as_slice() else {
            g.issue("unresolved_caller", &c.from);
            continue;
        };
        let owner = id("service", &[caller["service"].as_str().unwrap()]);
        if !g.uses.iter().any(|u| {
            u["type"] == "DECLARES_CLIENT"
                && u["from"] == owner
                && u["targetService"] == c.target
                && u["method"] == c.method
                && u["path"] == path("", &c.path)
        }) {
            g.issue("unresolved_client", &c.from);
            continue;
        }
        let mut proof = vec![];
        for s in &c.sources {
            if let Some(body) = i.files.get(&s.repo).and_then(|m| m.get(&s.file))
                && hash(body) == s.hash
                && s.line > 0
                && s.line <= body.lines().count()
            {
                proof.push(i.evidence(g, &s.repo, &s.file, s.line));
            }
        }
        if proof.len() != c.sources.len() {
            g.issue("stale", &c.from);
            continue;
        }
        g.uses.push(json!({"from":c.from,"type":"CALLS","targetService":c.target,"method":c.method,"path":path("",&c.path),"proof":{"kind":"manual","sources":proof}}));
    }
    for u in g.uses.clone() {
        let from = u["from"].as_str().unwrap();
        let targets = g
            .offers
            .iter()
            .filter(|v| {
                v["service"] == u["targetService"]
                    && v["method"] == u["method"]
                    && v["path"] == u["path"]
            })
            .collect::<Vec<_>>();
        if !g.nodes.contains_key(from) || targets.is_empty() {
            g.issue(
                if i.profile.discovery.is_some() && targets.is_empty() {
                    "missing_provider_contract"
                } else {
                    "unresolved"
                },
                from,
            );
            continue;
        }
        if targets.len() != 1 {
            g.issue("ambiguous", from);
            continue;
        }
        let target = targets[0];
        let key = target["id"].as_str().unwrap().to_owned();
        if g.offers.iter().filter(|v| v["id"] == key).count() != 1 {
            g.issue("conflict", &key);
            continue;
        }
        let mut proof = u["proof"].clone();
        proof["provider"] = target["source"].clone();
        g.edge(from, u["type"].as_str().unwrap(), &key, proof);
    }
}
