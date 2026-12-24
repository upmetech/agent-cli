use super::{inputs::Inputs, *};
pub fn response(a: &GraphArgs, i: &Inputs, g: Graph) -> Result<(Value, u8)> {
    let mut nodes = Set::new();
    let mut edges = Map::new();
    let mut truncated = false;
    let mut start = None;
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
                    if nodes.len() >= 100 && !nodes.contains(dest) {
                        truncated = true;
                        continue;
                    }
                    if nodes.insert(dest.to_owned()) {
                        next.insert(dest.to_owned());
                    }
                    edges.insert(key, e);
                }
                frontier = next;
                if frontier.is_empty() {
                    break;
                }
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
    let partial = truncated || !g.diagnostics.is_empty();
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
    let mut result = json!({"schemaVersion":"graph.v1","snapshotId":i.snapshot,"start":start,"inputs":i.meta,"freshness":"fresh","completeness":if partial{"partial"}else{"complete"},"scope":i.meta.keys().collect::<Vec<_>>(),"nodes":selected,"edges":links,"evidence":evidence,"diagnostics":g.diagnostics,"truncated":truncated,"coverage":{"offers":g.offers.len(),"uses":g.uses.len(),"edges":g.edges.len()}});
    if let Some(map) = i.inventory.as_object() {
        result["coverage"]
            .as_object_mut()
            .unwrap()
            .extend(map.clone());
    }
    if a.view.as_deref() == Some("services") {
        result["services"]=Value::Array(stats.into_iter().map(|((from,to),[declared,calls])|json!({"from":from,"to":to,"declared":declared,"calls":calls})).collect());
    }
    if truncated {
        result["truncationReason"] = json!("node_limit");
    }
    if matches!(a.command, Cmd::Screens) {
        result["screens"] = screens(&g);
    }
    if matches!(a.command, Cmd::Coverage) {
        result["uses"] = json!(g.uses);
    }
    if matches!(a.command, Cmd::Verify) {
        result["matches"] = json!(
            !g.diagnostics
                .iter()
                .any(|d| d["code"] == "verification_mismatch")
        )
    }
    Ok((result, u8::from(partial)))
}
pub fn print(v: &Value) {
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
