use super::*;
#[derive(Default)]
pub(super) struct Local {
    tables: Map<String, String>,
    pub daos: Map<String, String>,
}
fn getter(name: &str) -> String {
    let mut chars = name.chars();
    chars
        .next()
        .map(|c| c.to_lowercase().to_string() + chars.as_str())
        .unwrap_or_default()
}
pub(super) fn schema(i: &Inputs, a: &App, classes: &Index, g: &mut Graph) -> Map<String, Local> {
    let mut dbs = Set::new();
    if let Some(db) = i.profile.databases.get(&a.key) {
        dbs.insert(db.clone());
    }
    if i.profile.discovery.is_some() {
        for file in &a.files {
            if let Some(b) = i.files[&a.repo].get(file) {
                for m in rx!(r"(?s)@DriftDatabase\s*\((.*?)\)\s*class\s+(\w+)").captures_iter(b) {
                    dbs.insert(m[2].to_owned());
                }
            }
        }
    }
    dbs.into_iter()
        .map(|db| {
            let data = database(i, a, classes, g, &db);
            (db, data)
        })
        .collect()
}
fn database(i: &Inputs, a: &App, classes: &Index, g: &mut Graph, db: &str) -> Local {
    let mut out = Local::default();

    let Some(cl) = classes.get(db) else {
        g.issue("missing_database", db);
        return out;
    };
    let text = &i.files[&a.repo][&cl.file];
    let Some(attrs) = rx!(r"(?s)@DriftDatabase\s*\((.*?)\)\s*class\s+(\w+)")
        .captures_iter(text)
        .find(|c| &c[2] == db)
    else {
        g.issue("unregistered_database", db);
        return out;
    };
    let dbid = id("database", &[&a.key, db]);
    let source = i.evidence(g, &a.repo, &cl.file, cl.line);
    g.node(
        &dbid,
        "Database",
        json!({"engine":"drift","class":db,"source":source}),
    );
    if let Some(daos) = rx!(r"daos:\s*\[([^\]]*)\]").captures(&attrs[1]) {
        for dao in daos[1].split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if classes
                .get(dao)
                .is_some_and(|c| c.base.contains(&format!("DatabaseAccessor<{db}>")))
            {
                out.daos.insert(getter(dao), dao.to_owned());
            }
        }
    }
    let Some(tables) = rx!(r"tables:\s*\[([^\]]*)\]").captures(&attrs[1]) else {
        g.issue("unknown_tables", db);
        return out;
    };
    for table in tables[1]
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some(t) = classes
            .get(table)
            .filter(|t| t.base.contains("extends Table"))
        else {
            g.issue("table_out_of_scope", table);
            continue;
        };
        let mut columns = vec![];
        let mut pk = vec![];
        for body in &t.members {
            if let Some(c) = rx!(r"(\w+Column)\s+get\s+(\w+)\s*=>").captures(body) {
                columns
                    .push(json!({"name":c[2],"type":c[1],"nullable":body.contains(".nullable()")}));
            }
            if let Some(c) = rx!(r"get\s+primaryKey\s*=>\s*\{([^}]*)\}").captures(body) {
                pk.extend(
                    c[1].split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from),
                );
            }
        }
        let key = id("model", &[&a.key, db, &t.file, table]);
        let src = i.evidence(g, &a.repo, &t.file, t.line);
        g.node(
            &key,
            "Model",
            json!({"class":table,"columns":columns,"pk":pk,"source":src}),
        );
        g.edge(
            &dbid,
            "CONTAINS",
            &key,
            json!({"registration":source,"table":src}),
        );
        out.tables.insert(getter(table), key);
    }
    out
}
impl Local {
    pub(super) fn access(&self, g: &mut Graph, action: &str, body: &str, chain: &[String]) {
        for c in rx!(r"\b(select|into|update|delete)\s*\(\s*(\w+)\s*,?\s*\)").captures_iter(body) {
            let Some(table) = self.tables.get(&c[2]) else {
                g.issue("unresolved_table", action);
                continue;
            };
            let tail = &body[c.get(0).unwrap().end()..];
            let expression = rx!(r"\b(?:select|into|update|delete)\s*\(|;")
                .split(tail)
                .next()
                .unwrap_or_default();
            let (kind, mode) = match &c[1] {
                "select" if expression.contains(".watch") => ("WATCHES", "watch"),
                "select" if expression.contains(".get") => ("READS", "get"),
                "select" => {
                    g.issue("unresolved_read", action);
                    continue;
                }
                "into" if expression.contains("insertOnConflictUpdate") => ("WRITES", "upsert"),
                "into" if expression.contains(".insert") => ("WRITES", "insert"),
                "update" if expression.contains(".write") => ("WRITES", "update"),
                "delete" if expression.contains(".go(") => ("WRITES", "delete"),
                _ => {
                    g.issue("unresolved_write", action);
                    continue;
                }
            };
            g.edge(action, kind, table, json!({"access":mode,"sources":chain}));
        }
    }
}

#[test]
fn graph_separate_queries() {
    let mut db = Local::default();
    db.tables.insert("a".into(), "first".into());
    db.tables.insert("b".into(), "second".into());
    let mut g = Graph::default();
    db.access(
        &mut g,
        "event",
        "Future.wait([select(a).get(),select(b).watch()]);",
        &[],
    );
    assert!(
        g.edges
            .values()
            .any(|e| e["to"] == "first" && e["type"] == "READS")
    );
    assert!(
        g.edges
            .values()
            .any(|e| e["to"] == "second" && e["type"] == "WATCHES")
    );
}
