use super::*;
fn default_name(s: &str) -> String {
    use std::sync::LazyLock;
    static WORD: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new("([a-z0-9])([A-Z])").unwrap());
    static ACRONYM: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new("([A-Z])([A-Z][a-z])").unwrap());
    ACRONYM
        .replace_all(&WORD.replace_all(s, "${1}_${2}"), "${1}_${2}")
        .to_lowercase()
}
pub(super) fn relation(n: Ts<'_>) -> Option<&str> {
    let call = n.decorators().into_iter().find(|d| {
        matches!(
            d.get("function"),
            "OneToMany" | "OneToOne" | "ManyToOne" | "ManyToMany"
        )
    })?;
    call.args().first()?.field("body").map(Ts::raw)
}
fn options(n: Ts<'_>) -> Option<Ts<'_>> {
    n.args().into_iter().find(|a| a.kind() == "object")
}
pub(super) fn build(idx: &mut Index, g: &mut Graph) {
    let mut joins = vec![];
    let db = id("database", &["postgres", &idx.cfg.database]);
    g.node(
        &db,
        "Database",
        json!({"class":idx.cfg.database,"engine":"postgres"}),
    );
    for (&name, class) in &idx.classes {
        let Some(entity) = class.decl.decor("Entity") else {
            continue;
        };
        if class.imports.get("Entity") != Some(&"typeorm") {
            continue;
        }
        let explicit = entity
            .args()
            .first()
            .and_then(|a| a.literal().or_else(|| a.string("name")));
        if !entity.args().is_empty() && explicit.is_none() {
            g.issue("unsupported_entity", name);
            continue;
        }
        let table = explicit
            .map(str::to_owned)
            .unwrap_or_else(|| default_name(name));
        let key = idx.key(&table);
        let src = idx.evidence(g, class.file, entity);
        let mut pk = vec![];
        let mut columns = vec![];
        for n in class
            .members()
            .into_iter()
            .filter(|n| n.kind() == "public_field_definition")
        {
            let decorators = n.decorators();
            let primary = decorators.iter().any(|d| {
                matches!(
                    d.get("function"),
                    "PrimaryColumn" | "PrimaryGeneratedColumn"
                )
            });
            let Some(col) = decorators.into_iter().find(|d| {
                matches!(
                    d.get("function"),
                    "Column"
                        | "PrimaryColumn"
                        | "PrimaryGeneratedColumn"
                        | "CreateDateColumn"
                        | "UpdateDateColumn"
                        | "DeleteDateColumn"
                )
            }) else {
                continue;
            };
            let opts = options(col);
            let field = n.get("name");
            let column = opts.and_then(|a| a.string("name")).unwrap_or(field);
            if primary {
                pk.push(column)
            }
            let ty = opts
                .and_then(|a| a.string("type"))
                .or_else(|| col.args().first().and_then(|a| a.literal()));
            let nullable = opts
                .and_then(|a| a.prop("nullable"))
                .map(|a| a.raw() == "true")
                .unwrap_or(false);
            columns.push(json!({"name":column,"property":field,"type":ty,"nullable":nullable,"source":idx.evidence(g,class.file,n)}));
        }
        if g.nodes.contains_key(&key) {
            g.issue("conflict", &key);
            idx.models.retain(|_, k| k != &key);
            continue;
        }
        g.node(&key,"Model",json!({"class":name,"engine":"postgres","schema":idx.cfg.schema,"table":table,"origin":"typeorm","explicitName":explicit.is_some(),"columns":columns,"pk":pk,"source":src}));
        g.edge(&db, "CONTAINS", &key, json!({"table":src}));
        idx.models.insert(name, key);
    }
    for (&name, key) in &idx.models {
        let class = &idx.classes[name];
        for n in class.members() {
            let Some(target) = relation(n) else { continue };
            let Some(to) = idx
                .models
                .get(target)
                .filter(|_| class.resolves(target, &idx.classes[target]))
            else {
                continue;
            };
            if let Some(join) = n.decor("JoinTable").and_then(options) {
                let Some(table) = join.string("name") else {
                    g.issue("unknown_join_table", key);
                    continue;
                };
                let join_key = idx.key(table);
                let cols = ["joinColumn", "inverseJoinColumn"]
                    .map(|k| join.prop(k).and_then(|v| v.string("name")));
                let Some(pk) = g
                    .nodes
                    .get(&join_key)
                    .and_then(|v| v["properties"]["pk"].as_array())
                else {
                    g.issue("missing_join_model", &join_key);
                    continue;
                };
                joins.push((join, join_key.clone(), key, to));
                if cols[0] == cols[1]
                    || pk.len() != 2
                    || !cols
                        .iter()
                        .all(|c| c.is_some_and(|s| pk.contains(&json!(s))))
                {
                    g.issue("conflict", &join_key)
                }
            }
            let Some(join) = n.decor("JoinColumn") else {
                continue;
            };
            let opts = options(join);
            let dest = &g.nodes[to]["properties"];
            let Some(pk) = dest["pk"].as_array() else {
                continue;
            };
            let referenced =
                if let Some(field) = opts.and_then(|o| o.string("referencedColumnName")) {
                    dest["columns"]
                        .as_array()
                        .and_then(|c| c.iter().find(|v| v["property"] == field))
                        .and_then(|v| v["name"].as_str())
                } else if pk.len() == 1 {
                    pk[0].as_str()
                } else {
                    None
                };
            let Some(referenced) = referenced.map(str::to_owned) else {
                g.issue("unknown_join_column", key);
                continue;
            };
            let column = if let Some(c) = opts.and_then(|o| o.string("name")) {
                c.to_owned()
            } else {
                let Some(prop) = dest["columns"]
                    .as_array()
                    .and_then(|cols| cols.iter().find(|c| c["name"] == referenced))
                    .and_then(|c| c["property"].as_str())
                else {
                    continue;
                };
                let mut chars = prop.chars();
                let Some(first) = chars.next() else { continue };
                let candidate = format!(
                    "{}{}{}",
                    n.get("name"),
                    first.to_uppercase(),
                    chars.as_str()
                );
                if !g.nodes[key]["properties"]["columns"]
                    .as_array()
                    .is_some_and(|cols| cols.iter().any(|c| c["name"] == candidate))
                {
                    g.issue("unknown_join_column", key);
                    continue;
                }
                candidate
            };
            let source = idx.evidence(g, class.file, n);
            g.edge(key,"REFERENCES",to,json!({"origin":"typeorm","column":column,"targetColumn":referenced,"property":n.get("name"),"source":source}));
        }
    }

    // Reconcile both sides after all owning relations have been indexed.
    for (join, table, left, right) in joins {
        for (option, dest) in [("joinColumn", left), ("inverseJoinColumn", right)] {
            let col = join.prop(option);
            let name = col.and_then(|v| v.string("name"));
            let property = col.and_then(|v| v.string("referencedColumnName"));
            let target = &g.nodes[dest]["properties"];
            let column = match property {
                Some(prop) => target["columns"]
                    .as_array()
                    .and_then(|cs| cs.iter().find(|c| c["property"] == prop))
                    .and_then(|c| c["name"].as_str()),
                None => target["pk"]
                    .as_array()
                    .filter(|a| a.len() == 1)
                    .and_then(|a| a[0].as_str()),
            };
            let edge = id("REFERENCES", &[&table, dest]);
            if column.is_none()
                || !g
                    .edges
                    .get(&edge)
                    .and_then(|e| e["proofs"].as_array())
                    .is_some_and(|ps| {
                        ps.iter().any(|p| {
                            p["column"].as_str() == name && p["targetColumn"].as_str() == column
                        })
                    })
            {
                g.issue("conflict", &table);
            }
        }
    }
}
