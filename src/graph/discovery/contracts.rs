use super::*;
use crate::graph::inputs::Inputs;
pub(crate) fn classify(i: &Inputs, k: &str, g: &mut Graph) -> Vec<Service> {
    let Some(c) = &i.profile.discovery else {
        return vec![];
    };
    let files = &i.files[k];
    if c.roles.contains_key(k) || c.applications.contains_key(k) {
        return vec![];
    }
    let mut modules = Map::<String, Service>::new();
    let mut copies = Set::new();
    let mut orm = Set::new();
    for (file, raw) in files {
        let entity = file.ends_with(".ts") && raw.contains("typeorm");
        let placeholder = Value::Null;
        let doc = if entity {
            placeholder
        } else {
            if !matches!(file.rsplit('.').next(), Some("json" | "yaml" | "yml")) {
                continue;
            }
            if !raw.contains("openapi")
                && !raw.contains("swagger")
                && !raw.contains("clients:")
                && !file.contains("openapi")
                && !file.contains("swagger")
                && !file.starts_with("api/")
            {
                continue;
            }
            let Some(doc)=i.cache.borrow_mut().memo(file,"classification",||extract::document(raw).map(|v|json!({"clients":v["clients"],"openapi":v["openapi"],"swagger":v["swagger"],"paths":v["paths"].is_object()}))) else {
                g.issue("invalid_contract", &format!("{k}/{file}"));
                continue;
            };
            doc
        };
        let prefix = file
            .match_indices('/')
            .rev()
            .map(|(n, _)| &file[..=n])
            .find(|p| {
                ["package.json", "go.mod", "pubspec.yaml"]
                    .iter()
                    .any(|m| files.contains_key(&format!("{p}{m}")))
            })
            .unwrap_or("");
        if files.contains_key(&format!("{prefix}pubspec.yaml")) {
            continue;
        }
        let key = if prefix.is_empty() {
            k.into()
        } else {
            format!("{k}/{}", prefix.trim_end_matches('/'))
        };
        if entity {
            orm.insert(key.clone());
        }
        let svc = modules.entry(key.clone()).or_insert_with(|| Service {
            key,
            repo: k.into(),
            contracts: vec![],
            clients: Map::new(),
            generator: None,
            typeorm: None,
        });
        if let Some(clients) = doc["clients"].as_object() {
            for (name, path) in clients {
                if let Some(path) = path.as_str() {
                    if let Some(source) = extract::relative(file, path) {
                        copies.insert(source);
                    } else {
                        g.issue("invalid_client", file);
                        continue;
                    }
                    if let Some(target) = c.clients.get(k).and_then(|m| m.get(name)) {
                        svc.clients.insert(name.clone(), target.clone());
                    } else {
                        g.issue("unbound_client", &format!("{k}/{file}:{name}"))
                    }
                }
            }
            svc.generator = Some(file.clone());
            continue;
        }
        // A tag splitter emits an aggregate and a mirror of the source catalog.
        if files.contains_key(&format!("{prefix}api/index.json"))
            && files.contains_key(&format!("{prefix}swagger/tags/index.json"))
            && (file.starts_with(&format!("{prefix}swagger/tags/"))
                || file == &format!("{prefix}swagger-main.json"))
        {
            continue;
        }
        if file
            .split('/')
            .any(|p| matches!(p, "clients" | "contracts" | "api-spec"))
        {
            continue;
        }
        if (doc["openapi"].as_str().is_some_and(|s| s.starts_with("3.")) || doc["swagger"] == "2.0")
            && doc["paths"] == true
        {
            svc.contracts.push(file.clone());
        }
    }
    modules
        .into_values()
        .filter_map(|mut s| {
            s.contracts.retain(|f| !copies.contains(f));
            (orm.contains(&s.key) || !s.contracts.is_empty() || s.generator.is_some()).then_some(s)
        })
        .collect()
}
