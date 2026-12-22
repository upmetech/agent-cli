use super::{inputs::Inputs, *};
use regex::Regex;
macro_rules! rx {
    ($s:literal) => {{
        static R: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| Regex::new($s).unwrap());
        &*R
    }};
}
// Retain byte offsets and line locations while excluding comments and strings
// from dispatch and method-call matching. Annotations still need their paths.
fn code_only(node: tree_sitter::Node, raw: &str) -> String {
    let mut bytes = raw.as_bytes()[node.byte_range()].to_vec();
    let mut pending = vec![node];
    while let Some(n) = pending.pop() {
        if matches!(
            n.kind(),
            "comment" | "documentation_comment" | "string_literal"
        ) {
            for b in
                &mut bytes[n.start_byte() - node.start_byte()..n.end_byte() - node.start_byte()]
            {
                if *b != b'\n' {
                    *b = b' '
                }
            }
        } else {
            let mut cursor = n.walk();
            pending.extend(n.named_children(&mut cursor));
        }
    }
    String::from_utf8(bytes).expect("whole Dart syntax ranges")
}
struct Member {
    code: String,
    body: String,
    line: usize,
}
mod drift;
struct Class {
    members: Vec<String>,
    file: String,
    line: usize,
    base: String,
    methods: Map<String, Member>,
    fields: Map<String, String>,
    handlers: Map<String, String>,
}
type Index = Map<String, Class>;
fn child<'t>(n: tree_sitter::Node<'t>, kind: &str) -> Option<tree_sitter::Node<'t>> {
    let mut c = n.walk();
    n.named_children(&mut c).find(|m| m.kind() == kind)
}
fn index(files: &Map<String, String>, g: &mut Graph) -> Index {
    let mut classes = Index::new();
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_dart::LANGUAGE.into())
        .expect("Dart grammar ABI");
    let mut duplicates = Set::new();
    for (file, raw) in files.iter().filter(|(k, _)| k.ends_with(".dart")) {
        let Some(tree) = parser.parse(raw, None) else {
            g.issue("parse", file);
            continue;
        };
        let root = tree.root_node();
        if root.has_error() {
            g.issue("partial_parse", file)
        }
        let mut cur = root.walk();
        for node in root
            .named_children(&mut cur)
            .filter(|n| n.kind() == "class_declaration")
        {
            let (Some(name), Some(body)) = (child(node, "identifier"), child(node, "class_body"))
            else {
                continue;
            };
            let name = &raw[name.byte_range()];
            let mut cl = Class {
                members: vec![],
                file: file.clone(),
                line: node.start_position().row + 1,
                base: raw[node.start_byte()..body.start_byte()].to_string(),
                methods: Map::new(),
                fields: Map::new(),
                handlers: Map::new(),
            };
            let mut cur = body.walk();
            for m in body
                .named_children(&mut cur)
                .filter(|n| n.kind() == "member_declaration")
            {
                let text =
                    rx!(r"(?m)//[^\n]*|(?s:/\*.*?\*/)").replace_all(&raw[m.byte_range()], "");
                if cl.base.contains("extends Table") {
                    cl.members.push(text.to_string());
                }
                if let Some(cap) =
                    rx!(r"^(?:late\s+)?(?:final\s+)?(\w+)\??\s+(\w+)\s*;").captures(&text)
                {
                    cl.fields.insert(cap[2].into(), cap[1].into());
                    continue;
                }
                let code = rx!(r"(?s)^\s*(?:@\w+(?:\.\w+)*(?:\([^)]*\))?\s*)*").replace(&text, "");
                let Some(cap) = rx!(r"^([\w.<>,?\s]+?)\s*\(").captures(&code) else {
                    continue;
                };
                let method = cap[1].split_whitespace().last().unwrap();
                if method == name {
                    for x in rx!(r"\bon\s*<\s*(\w+)\s*>\s*\(\s*(\w+)").captures_iter(&text) {
                        cl.handlers.insert(x[1].into(), x[2].into());
                    }
                }
                cl.methods.insert(
                    method.into(),
                    Member {
                        body: text.to_string(),
                        code: code_only(m, raw),
                        line: m.start_position().row + 1,
                    },
                );
            }
            if classes.insert(name.into(), cl).is_some() {
                duplicates.insert(name.to_string());
            }
        }
    }
    for k in duplicates {
        classes.remove(&k);
        g.issue("ambiguous_class", &k)
    }
    classes
}
fn routes(files: &Map<String, String>, screen: &str) -> Set<String> {
    let mut out = Set::new();
    let mut constants = Map::new();
    for body in files.values() {
        for c in rx!(r#"\bconst\s+(?:String\s+)?(\w+)\s*=\s*['"](/[^'"]*)['"]"#).captures_iter(body)
        {
            constants.insert(c[1].to_owned(), c[2].to_owned());
        }
    }
    for (file, body) in files {
        if !file.ends_with(".dart") {
            continue;
        }
        for route in body.split("GoRoute(").skip(1) {
            let route = route.split("routes:").next().unwrap();
            if route.contains(&format!("{screen}("))
                && let Some(c) = rx!(r#"\bpath:\s*(?:['"]([^'"]+)['"]|\w+\.(\w+))"#).captures(route)
            {
                if let Some(path) = c.get(1) {
                    out.insert(path.as_str().into());
                } else if let Some(path) = constants.get(&c[2]) {
                    out.insert(path.clone());
                }
            }
        }
    }
    out
}
pub(super) fn extract_app(i: &Inputs, a: &App, g: &mut Graph) {
    let files = &i.files[&a.repo];
    let scoped: Map<_, _> = a
        .files
        .iter()
        .filter_map(|path| files.get(path).map(|body| (path.clone(), body.clone())))
        .collect();
    let index = index(&scoped, g);
    let Some(raw) = files.get(&a.contract) else {
        return;
    };
    let api = extract::routes(raw, &a.contract, files, g);
    let ctx = Context {
        local: drift::schema(i, a, &index, g),
        inputs: i,
        app: a,
        index: &index,
        api: &api,
    };
    for cl in index.values() {
        let Some(screen) = rx!(r"\bState\s*<\s*(\w+)\s*>").captures(&cl.base) else {
            continue;
        };
        let screen = &screen[1];
        let Some(widget) = index.get(screen) else {
            continue;
        };
        let key = id("screen", &[&a.key, &widget.file, screen]);
        let src = i.evidence(g, &a.repo, &widget.file, widget.line);
        g.node(
            &key,
            "Screen",
            json!({"class":screen,"routes":routes(&scoped,screen),"source":src}),
        );
        for (method, m) in &cl.methods {
            for event in rx!(r"\badd\s*\(\s*(?:const\s+)?(\w+)\s*\(").captures_iter(&m.code) {
                let name = &event[1];
                let prefix = &m.code[..event.get(0).unwrap().start()];
                let receiver = if let Some(cascade) = prefix.trim_end().strip_suffix("..") {
                    rx!(r"(?s)(\w+)\s*\([^;]*\)\s*$")
                        .captures(cascade.rsplit([';', '=', '{']).next().unwrap())
                        .map(|c| c[1].to_owned())
                } else {
                    rx!(r"(\w+)\s*\.\s*$")
                        .captures(prefix)
                        .and_then(|c| cl.fields.get(&c[1]).cloned())
                };
                let Some(receiver) = receiver else { continue };
                if !index
                    .get(&receiver)
                    .is_some_and(|v| v.handlers.contains_key(name))
                {
                    if receiver.ends_with("Bloc") {
                        g.issue("unresolved_handler", name)
                    }
                    continue;
                }
                let trigger = rx!(r"\b(on\w+)\s*:")
                    .captures_iter(prefix)
                    .last()
                    .map_or(method.as_str(), |c| c.get(1).unwrap().as_str());
                let action = id("action", &[&a.key, &widget.file, screen, trigger, name]);
                let proof = i.evidence(
                    g,
                    &a.repo,
                    &cl.file,
                    m.line + prefix.lines().count().saturating_sub(1),
                );
                g.node(&action, "Action", json!({"trigger":trigger,"event":name}));
                g.edge(&key, "CONTAINS", &action, json!({"source":proof}));
                let bloc = &receiver;
                if let Some(handler) = index.get(bloc) {
                    let src = i.evidence(g, &a.repo, &handler.file, handler.line);
                    ctx.walk(
                        g,
                        &action,
                        bloc,
                        &handler.handlers[name],
                        vec![src],
                        &mut Set::new(),
                    );
                } else {
                    g.issue("unresolved_handler", &action)
                }
            }
            for cap in rx!(r"\b(\w+Cubit)\s*\([^()]*\)\.\.(\w+)\(").captures_iter(&m.code) {
                let action = id(
                    "action",
                    &[&a.key, &widget.file, screen, method, &cap[1], &cap[2]],
                );
                g.node(&action, "Action", json!({"trigger":method,"method":cap[2]}));
                let src = i.evidence(g, &a.repo, &cl.file, m.line);
                g.edge(&key, "CONTAINS", &action, json!({"source":src}));
                ctx.walk(g, &action, &cap[1], &cap[2], vec![], &mut Set::new());
            }
        }
    }
}
struct Context<'a> {
    local: drift::Local,
    inputs: &'a Inputs,
    app: &'a App,
    index: &'a Index,
    api: &'a [Value],
}
impl Context<'_> {
    fn walk(
        &self,
        g: &mut Graph,
        action: &str,
        class: &str,
        method: &str,
        mut chain: Vec<String>,
        seen: &mut Set<(String, String)>,
    ) {
        if !seen.insert((class.into(), method.into())) {
            return;
        }
        if chain.len() > 32 {
            g.issue("path_limit", action);
            return;
        }
        let Some(cl) = self.index.get(class) else {
            g.issue("unresolved_class", class);
            return;
        };
        let Some(m) = cl.methods.get(method) else {
            g.issue("unresolved_method", method);
            return;
        };
        chain.push(self.inputs.evidence(g, &self.app.repo, &cl.file, m.line));
        if let Some(c) = rx!(r#"@(GET|POST|DELETE|PUT|PATCH|HEAD)\(\s*path:\s*['"]([^'"]+)['"]"#)
            .captures(&m.body)
        {
            let pattern = extract::path("", &c[2]);
            let matches = self
                .api
                .iter()
                .filter(|v| v["method"] == c[1] && (v["route"] == pattern || v["path"] == pattern))
                .collect::<Vec<_>>();
            if let [op] = matches.as_slice() {
                chain.push(self.inputs.evidence(
                    g,
                    &self.app.repo,
                    &self.app.contract,
                    op["line"].as_u64().unwrap() as usize,
                ));
                g.uses.push(json!({"from":action,"type":"CALLS","targetService":self.app.provider,"method":op["method"],"path":op["path"],"proof":{"kind":"dart","sources":chain}}));
            } else {
                g.issue("client_contract_mismatch", action)
            }
            return;
        }
        let body = &m.code;
        if cl.base.contains("DatabaseAccessor") {
            self.local.access(g, action, body, &chain);
        }
        let mut receivers = cl.fields.clone();
        for alias in rx!(r"\bfinal\s+(\w+)\s*=\s*(\w+)\s*;").captures_iter(body) {
            if let Some(ty) = cl.fields.get(&alias[2]) {
                receivers.insert(alias[1].into(), ty.clone());
            }
        }
        for cap in rx!(r"\b(\w+)\s*\.\s*(\w+Dao)\s*\.\s*(\w+)\s*\(").captures_iter(body) {
            if let Some(dao) = self.local.daos.get(&cap[2])
                && let Some(db) = self.inputs.profile.databases.get(&self.app.key)
                && receivers.get(&cap[1]) == Some(db)
            {
                self.walk(g, action, dao, &cap[3], chain.clone(), seen);
            } else {
                g.issue("unresolved_dao", &cap[2])
            }
        }
        if body.contains("readCached:")
            && body.contains("fetchFresh:")
            && body.contains("_cache.get()")
        {
            g.nodes.get_mut(action).unwrap()["properties"]["cache"] =
                json!({"memory":true,"read":"on-memory-miss","fresh":"independent"});
        }
        for c in rx!(r"\b(?:(\w+)\s*\??\.\s*)?(\w+)\s*\(").captures_iter(body) {
            let target = match c.get(1).map(|s| s.as_str()) {
                None | Some("this") if cl.methods.contains_key(&c[2]) => class,
                Some(receiver) if cl.fields.contains_key(receiver) => &cl.fields[receiver],
                _ => continue,
            };
            if self.index.contains_key(target) {
                self.walk(g, action, target, &c[2], chain.clone(), seen);
            } else if target.ends_with("Repository") || target.ends_with("Provider") {
                g.issue("unresolved_class", target)
            }
        }
    }
}
