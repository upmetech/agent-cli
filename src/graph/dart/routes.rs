use super::*;
#[derive(Default)]
pub(super) struct Registration {
    pub paths: Set<String>,
    pub proofs: Set<String>,
}
pub(super) fn discover(
    i: &Inputs,
    a: &App,
    files: &Map<String, String>,
    index: &Index,
    libs: &libraries::Libraries,
    g: &mut Graph,
) -> Map<String, Registration> {
    let mut out = Map::<String, Registration>::new();
    let mut constants = Map::new();
    for body in files.values() {
        if !body.contains("const") {
            continue;
        }
        let mut owner = "";
        for c in rx!(r#"\bclass\s+(\w+)|\bconst\s+(?:String\s+)?(\w+)\s*=\s*['"]([^'"]*)['"]"#)
            .captures_iter(body)
        {
            if let Some(n) = c.get(1) {
                owner = n.as_str();
                continue;
            }
            constants.insert(format!("{}.{}", owner, &c[2]), c[3].to_owned());
            constants.entry(c[2].to_owned()).or_insert(c[3].to_owned());
        }
    }
    for (file, raw) in files {
        if !raw.contains("GoRoute") && !raw.contains("MaterialPageRoute") {
            continue;
        }
        let mut bytes = raw.as_bytes().to_owned();
        for m in rx!(r"(?m)//[^\n]*|(?s:/\*.*?\*/)").find_iter(raw) {
            for b in &mut bytes[m.range()] {
                if *b != b'\n' {
                    *b = b' '
                }
            }
        }
        let body = String::from_utf8(bytes).unwrap();
        for m in rx!(r"\b(?:Stateful)?ShellRoute(?:\.indexedStack)?\s*\(").find_iter(&body) {
            let line = body[..m.start()].bytes().filter(|b| *b == b'\n').count() + 1;
            g.skipped
                .push(json!({"repo":a.repo,"file":file,"line":line,"reason":"shell"}));
        }
        let mut parents: Vec<(usize, String)> = vec![];
        for m in rx!(r"\b(?:GoRoute|MaterialPageRoute)(?:<[^>]*>)?\s*\(").find_iter(&body) {
            let push = m.as_str().starts_with("Material");
            if push
                && !body[..m.start()]
                    .rsplit(';')
                    .next()
                    .unwrap()
                    .contains("push")
            {
                continue;
            }
            parents.retain(|(end, _)| *end > m.start());
            let rest = &body[m.end()..];
            let mut depth = 1;
            let end = rx!(r#"'[^']*'|"[^"]*"|[()]"#)
                .find_iter(rest)
                .find_map(|x| {
                    match x.as_str() {
                        "(" => depth += 1,
                        ")" => depth -= 1,
                        _ => {}
                    };
                    (depth == 0).then_some(x.start())
                })
                .unwrap_or(rest.len());
            let route = rest[..end].split("routes:").next().unwrap();
            let path = rx!(r#"\bpath:\s*(?:['"]([^'"]+)['"]|([\w.]+))"#)
                .captures(route)
                .and_then(|c| {
                    c.get(1)
                        .map(|p| p.as_str().to_owned())
                        .or_else(|| constants.get(&c[2]).cloned())
                });
            let line = body[..m.start()].bytes().filter(|b| *b == b'\n').count() + 1;
            let location = format!("{file}:{line}");
            let path = match path {
                Some(p) if p.starts_with('/') => p,
                Some(p) if !parents.is_empty() => {
                    format!("{}/{}", parents.last().unwrap().1.trim_end_matches('/'), p)
                }
                _ if push => String::new(),
                _ => {
                    g.issue("dynamic_route", &location);
                    continue;
                }
            };
            parents.push((m.end() + end, path.clone()));
            let Some(builder) = rx!(r"\b(?:builder|pageBuilder)\s*:").find(route) else {
                if route.contains("redirect:") {
                    g.skipped
                        .push(json!({"repo":a.repo,"file":file,"line":line,"reason":"redirect"}));
                } else {
                    g.issue("unresolved_route", &location);
                }
                continue;
            };
            let mut candidates = Set::new();
            let mut pending = vec![&route[builder.end()..]];
            let mut visited = Set::new();
            while let Some(expr) = pending.pop() {
                for c in rx!(r"\b((?:\w+\.)?\w+)\s*\(").captures_iter(expr) {
                    let name = &c[1];
                    if let Some(k) = libs.resolve(index, file, name)
                        && (index[&k].base.contains("StatefulWidget")
                            || index[&k].base.contains("StatelessWidget"))
                    {
                        candidates.insert(k);
                        continue;
                    }
                    if visited.len() < 12
                        && visited.insert(name.to_owned())
                        && name.starts_with(|c: char| c.is_lowercase() || c == '_')
                    {
                        for f in rx!(r"(?ms)^(\w+)\s+(\w+)\s*\([^();]*\)\s*\{(.*?)^\}")
                            .captures_iter(&body)
                        {
                            if &f[2] == name
                                && rx!(r"\breturn\s+(?:const\s+)?(\w+)\s*\(")
                                    .captures_iter(&f[3])
                                    .any(|m| m[1] == f[1])
                                && let Some(k) = libs.resolve(index, file, &f[1])
                                && index[&k].base.contains("Widget")
                            {
                                candidates.insert(k);
                            }
                        }
                        for f in rx!(r"(?s)\b(\w+)\s*\([^();]*\)\s*(?:=>|\{\s*return)\s*([^;]+);")
                            .captures_iter(&body)
                        {
                            if &f[1] == name {
                                pending.push(f.get(2).unwrap().as_str())
                            }
                        }
                    }
                }
            }
            if candidates.len() != 1 {
                g.issue(
                    if candidates.is_empty() {
                        "unresolved_route"
                    } else {
                        "ambiguous_route"
                    },
                    &location,
                );
                continue;
            }
            let reg = out.entry(candidates.pop_first().unwrap()).or_default();
            if !push {
                reg.paths.insert(path);
            }
            reg.proofs.insert(i.evidence(g, &a.repo, file, line));
        }
    }
    out
}
