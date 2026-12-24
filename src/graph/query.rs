use super::{inputs::Inputs, *};
pub fn response(a: &GraphArgs, i: &Inputs, g: Graph) -> Result<(Value, u8)> {
    let mut nodes = Set::new();
    let mut edges = Map::new();
    let mut truncated = false;
    let mut start = None;
    let mut next_cursor = None;
    let mut continuation = None;
    let mut scope = Set::new();
    let resolved;
    let command = if let Cmd::Visualize { screen } = &a.command {
        ensure!(
            a.view.is_none() && a.depth == 2,
            "visualize requires the default view and depth"
        );
        let mut matches = g.nodes.iter().filter(|(key, n)| {
            n["type"] == "Screen" && (*key == screen || n["properties"]["class"] == *screen)
        });
        let (key, _) = matches.next().context("unknown_id")?;
        ensure!(matches.next().is_none(), "ambiguous_screen");
        resolved = Cmd::Show { id: key.clone() };
        &resolved
    } else {
        &a.command
    };
    match command {
        Cmd::Show { id } | Cmd::Callers { id } => {
            ensure!(g.nodes.contains_key(id), "unknown_id");
            start = Some(id);
            let mut order = vec![];
            let reverse = matches!(a.command, Cmd::Callers { .. });
            let data = a.view.as_deref() == Some("data");
            let mut frontier = Set::from([id.clone()]);
            nodes.insert(id.clone());
            let waterfall = matches!(a.command, Cmd::Visualize { .. });
            let depth = if waterfall { 3 } else { a.depth };
            for level in 0..depth {
                let mut next = Set::new();
                for (key, e) in &g.edges {
                    let k = e["type"].as_str().unwrap();
                    let f = e["from"].as_str().unwrap();
                    let t = e["to"].as_str().unwrap();
                    if (waterfall
                        && level == 2
                        && !(f.starts_with("operation:") && matches!(k, "READS" | "WRITES")))
                        || (k == "REFERENCES" && a.view.as_deref() != Some("schema"))
                    {
                        continue;
                    }
                    let dest = if data {
                        if !matches!(k, "CONTAINS" | "READS" | "WRITES" | "WATCHES") {
                            continue;
                        }
                        if frontier.contains(t) {
                            f
                        } else if frontier.contains(f) {
                            t
                        } else {
                            continue;
                        }
                    } else if reverse {
                        if frontier.contains(t)
                            && matches!(k, "CALLS" | "CONTAINS" | "READS" | "WRITES" | "WATCHES")
                        {
                            f
                        } else {
                            continue;
                        }
                    } else if frontier.contains(f) {
                        t
                    } else {
                        continue;
                    };

                    if nodes.insert(dest.to_owned()) {
                        next.insert(dest.to_owned());
                    }
                    if edges.insert(key, e).is_none() {
                        order.push((key, e));
                    }
                }
                frontier = next;
                if frontier.is_empty() {
                    break;
                }
            }
            scope = std::mem::take(&mut nodes);
            edges.clear();
            let fingerprint = hash(format!(
                "{:?}",
                (&i.snapshot, id, reverse, depth, &a.view, waterfall)
            ));
            let offset = if let Some(token) = &a.cursor {
                let (version, n) = token.split_once('.').context("invalid_cursor")?;
                let n = n.parse::<usize>().ok().context("invalid_cursor")?;
                ensure!(version == fingerprint && n < order.len(), "invalid_cursor");
                n
            } else {
                0
            };
            nodes.insert(id.clone());
            for (n, (key, e)) in order.into_iter().enumerate().skip(offset) {
                let ends = [e["from"].as_str().unwrap(), e["to"].as_str().unwrap()];
                if nodes.len() + ends.iter().filter(|s| !nodes.contains(**s)).count() > 100 {
                    if waterfall {
                        continuation = Some(ends[1]);
                    } else {
                        next_cursor = Some(format!("{fingerprint}.{n}"));
                    }
                    truncated = true;
                    break;
                }
                nodes.extend(ends.into_iter().map(String::from));
                edges.insert(key, e);
            }
        }
        Cmd::Build => {
            nodes.extend(g.nodes.keys().cloned());
            edges.extend(g.edges.iter());
        }
        _ => {}
    }
    let mut stats = Map::<(String, String), [usize; 2]>::new();
    if a.view.as_deref() == Some("services") {
        for e in g.edges.values() {
            let src = e["from"].as_str().unwrap();
            let dst = e["to"].as_str().unwrap();
            let from = if e["type"] == "DECLARES_CLIENT" {
                src.to_owned()
            } else if e["type"] == "CALLS" && src.starts_with("operation:") {
                id(
                    "service",
                    &[g.nodes[src]["properties"]["service"].as_str().unwrap()],
                )
            } else {
                continue;
            };
            let to = id(
                "service",
                &[g.nodes[dst]["properties"]["service"].as_str().unwrap()],
            );
            if start.is_none_or(|s| s == &from || s == &to) {
                stats.entry((from, to)).or_default()[usize::from(e["type"] == "CALLS")] += 1;
            }
        }
    }
    let project = !g.diagnostics.is_empty();
    let partial = truncated || project;
    let scoped = start.is_some() && i.profile.discovery.is_some();
    let mut diagnostics = vec![];
    let mut reasons = Map::<String, usize>::new();
    for d in &g.diagnostics {
        let code = d["code"].as_str().unwrap();
        *reasons.entry(code.to_owned()).or_default() += 1;
        if !scoped
            || scope.contains(d["item"].as_str().unwrap_or(""))
            || matches!(
                code,
                "verification_mismatch" | "parse_error_global" | "inputs_changed"
            )
        {
            let mut row = d.clone();
            row["id"] = json!(hash(d.to_string()));
            diagnostics.push(row);
        }
    }
    let incomplete = truncated || !diagnostics.is_empty();
    let uses = g
        .uses
        .iter()
        .filter(|u| start.is_none() || nodes.contains(u["from"].as_str().unwrap()))
        .map(|u| {
            let mut v = u.clone();
            let matches = g
                .offers
                .iter()
                .filter(|o| {
                    o["service"] == u["targetService"]
                        && o["method"] == u["method"]
                        && o["path"] == u["path"]
                })
                .collect::<Vec<_>>();
            v["status"] = json!(match matches.as_slice() {
                [] => "missing_provider_contract",
                [one]
                    if g.edges.contains_key(&id(
                        u["type"].as_str().unwrap(),
                        &[u["from"].as_str().unwrap(), one["id"].as_str().unwrap()]
                    )) =>
                    "resolved",
                _ => "ambiguous",
            });
            v
        })
        .collect::<Vec<_>>();
    let mut evidence = Map::new();
    let selected = nodes.iter().map(|k| &g.nodes[k]).collect::<Vec<_>>();
    let links = edges.values().copied().collect::<Vec<_>>();
    fn include<'a>(v: &Value, out: &mut Map<&'a String, &'a Value>, g: &'a Graph) {
        match v {
            Value::String(s) => {
                if let Some((k, x)) = g.evidence.get_key_value(s) {
                    out.insert(k, x);
                }
            }
            Value::Array(a) => {
                for x in a {
                    include(x, out, g)
                }
            }
            Value::Object(o) => {
                for x in o.values() {
                    include(x, out, g)
                }
            }
            _ => {}
        }
    }
    for v in selected.iter().chain(links.iter()) {
        include(v, &mut evidence, &g)
    }
    for v in diagnostics.iter().chain(&uses) {
        include(v, &mut evidence, &g)
    }
    let mut result = json!({"schemaVersion":"graph.v1","snapshotId":i.snapshot,"start":start,"inputs":i.meta,"freshness":"fresh","completeness":if partial{"partial"}else{"complete"},"scope":i.meta.keys().collect::<Vec<_>>(),"nodes":selected,"edges":links,"evidence":evidence,"projectCompleteness":if project{"partial"}else{"complete"},"selectionCompleteness":if incomplete{"partial"}else{"complete"},"diagnostics":diagnostics,"nextCursor":next_cursor,"truncated":truncated,"coverage":{"offers":g.offers.len(),"uses":g.uses.len(),"edges":g.edges.len()}});
    if let Some(map) = i.inventory.as_object() {
        result["coverage"]
            .as_object_mut()
            .unwrap()
            .extend(map.clone());
    }
    if a.view.as_deref() == Some("services") {
        result["services"]=Value::Array(stats.into_iter().map(|((from,to),[declared,calls])|json!({"from":from,"to":to,"declared":declared,"calls":calls})).collect());
    }
    result["coverage"]["reasons"] = json!(reasons);
    if i.profile.discovery.is_some() {
        coverage(&mut result, &g);
    }
    if truncated {
        result["continueAt"] = json!(continuation);
        result["truncationReason"] = json!("node_limit");
    }
    if matches!(a.command, Cmd::Screens) {
        result["screens"] = screens(&g);
    }
    if matches!(
        a.command,
        Cmd::Coverage | Cmd::Build | Cmd::Visualize { .. } | Cmd::Show { .. } | Cmd::Callers { .. }
    ) {
        result["uses"] = json!(uses);
    }
    if matches!(a.command, Cmd::Verify) {
        result["matches"] = json!(
            !g.diagnostics
                .iter()
                .any(|d| d["code"] == "verification_mismatch")
        )
    }
    Ok((result, u8::from(incomplete)))
}
pub fn print(v: &Value) {
    if let Some(token) = v["nextCursor"].as_str() {
        println!("--cursor {token}");
    }
    if let Some(rows) = v["screens"].as_array() {
        for row in rows {
            println!("{} {}", row["id"], row["routes"]);
        }
    }
    println!(
        "{} · {} · {}",
        v["snapshotId"], v["freshness"], v["completeness"]
    );
    if let Some(nodes) = v["nodes"].as_array() {
        for n in nodes {
            println!("{}", n["id"].as_str().unwrap())
        }
    }
    if let Some(edges) = v["edges"].as_array() {
        for e in edges {
            println!("{} → {} → {}", e["from"], e["type"], e["to"])
        }
        if edges.is_empty() && v["completeness"] == "partial" {
            println!("В проверенной части вызовов не найдено")
        }
    }
    if let Some(diags) = v["diagnostics"].as_array() {
        for d in diags {
            println!("{d}")
        }
    }
    if let Some(items) = v["services"].as_array() {
        for item in items {
            println!("{item}")
        }
    }
    if v["coverage"].is_object() {
        println!("{}", v["coverage"])
    }
}
fn screens(g: &Graph) -> Value {
    let mut rows = vec![];
    for (key, n) in &g.nodes {
        if n["type"] != "Screen" {
            continue;
        }
        let mut known = Set::from([key.as_str()]);
        for kind in ["CONTAINS", "CALLS", "READS", "WATCHES", "WRITES"] {
            for e in g.edges.values() {
                if e["type"] == kind && known.contains(e["from"].as_str().unwrap()) {
                    known.insert(e["to"].as_str().unwrap());
                }
            }
        }
        let count = |prefix: &str| known.iter().filter(|k| k.starts_with(prefix)).count();
        let issues = g
            .diagnostics
            .iter()
            .filter(|d| d["item"].as_str().is_some_and(|s| known.contains(s)))
            .map(|d| hash(d.to_string()))
            .collect::<Vec<_>>();
        rows.push(json!({"id":key,"class":n["properties"]["class"],"routes":n["properties"]["routes"],"actionCount":count("action:"),"apiCount":count("operation:"),"localModelCount":count("model:")-count("model:postgres:"),"postgresModelCount":count("model:postgres:"),"diagnosticIds":issues,"completeness":if issues.is_empty(){"complete"}else{"partial"}}));
    }
    Value::Array(rows)
}
fn coverage(v: &mut Value, g: &Graph) {
    let mut buckets = Map::<(String, String), Map<String, usize>>::new();
    let mut count = |repo: &str, kind: &str, status: &str| {
        let bucket = buckets
            .entry((repo.into(), kind.into()))
            .or_insert_with(|| {
                [
                    "resolved",
                    "ambiguous",
                    "skipped",
                    "unresolved",
                    "candidates",
                ]
                .into_iter()
                .map(|s| (s.into(), 0))
                .collect()
            });
        *bucket.get_mut(status).unwrap() += 1;
        *bucket.get_mut("candidates").unwrap() += 1;
    };
    let owner = |src: &Value| {
        src.as_str()
            .and_then(|s| g.evidence.get(s))
            .and_then(|v| v["repo"].as_str())
    };
    for n in g.nodes.values() {
        let p = &n["properties"];
        if let Some(repo) = owner(&p["source"]) {
            count(repo, n["type"].as_str().unwrap(), "resolved");
            if let Some(paths) = p["registrations"].as_array() {
                for _ in paths {
                    count(repo, "routes", "resolved")
                }
            }
            if p["handler"].is_string() {
                count(repo, "handlers", "resolved")
            }
        }
    }
    for e in g
        .edges
        .values()
        .filter(|e| e["type"] == "CONTAINS" && e["to"].as_str().unwrap().starts_with("action:"))
    {
        if let Some(repo) = owner(&e["proofs"][0]["source"]) {
            count(repo, "Action", "resolved")
        }
    }
    for d in &g.diagnostics {
        if let Some(repo) = d["repo"].as_str() {
            match d["code"].as_str().unwrap() {
                "ambiguous_route" => count(repo, "routes", "ambiguous"),
                "unresolved_route" | "dynamic_route" => count(repo, "routes", "unresolved"),
                "handler_without_contract" => count(repo, "handlers", "unresolved"),
                "ambiguous_handler" => count(repo, "handlers", "ambiguous"),
                _ => {}
            }
        }
    }
    for skip in &g.skipped {
        count(skip["repo"].as_str().unwrap(), "routes", "skipped");
    }
    v["coverage"]["skipped"] = json!(g.skipped);
    for ((repo, kind), b) in buckets {
        v["coverage"]["repositories"][repo]["analyzers"][kind] = json!(b);
    }
}
