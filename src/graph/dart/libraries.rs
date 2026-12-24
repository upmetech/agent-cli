use super::*;
#[derive(Default)]
pub(super) struct Libraries {
    strict: bool,
    imports: Map<String, Vec<(String, String, bool)>>,
}
impl Libraries {
    pub fn new(files: &Map<String, String>, strict: bool, package: Option<&str>) -> Self {
        let mut out = Self {
            strict,
            ..Default::default()
        };
        for (f, b) in files {
            for m in rx!(r#"(?m)^\s*(import|export|part)\s+['"]([^'"]+)['"](?:\s+as\s+(\w+))?"#)
                .captures_iter(b)
            {
                let mut path = Path::new(f).parent().unwrap().to_path_buf();
                let src = &m[2];
                if src.starts_with("package:") {
                    let Some((pkg, tail)) = src.split_once('/') else {
                        continue;
                    };
                    if strict && pkg.strip_prefix("package:") != package {
                        continue;
                    }
                    path = Path::new(f.split("lib/").next().unwrap())
                        .join("lib")
                        .join(tail);
                } else {
                    for piece in src.split('/') {
                        if piece == ".." {
                            path.pop();
                        } else if piece != "." {
                            path.push(piece)
                        }
                    }
                }
                let dest = path.to_string_lossy().to_string();
                if files.contains_key(&dest) {
                    if &m[1] == "part" {
                        out.imports.entry(dest.clone()).or_default().push((
                            f.clone(),
                            String::new(),
                            true,
                        ));
                    }
                    out.imports.entry(f.clone()).or_default().push((
                        dest,
                        m.get(3).map_or("", |x| x.as_str()).into(),
                        &m[1] != "import",
                    ));
                }
            }
        }
        out
    }
    pub fn resolve(&self, index: &Index, file: &str, symbol: &str) -> Option<String> {
        let (alias, name) = symbol.split_once('.').unwrap_or(("", symbol));
        let local = format!("{file}#{name}");
        if alias.is_empty() && index.contains_key(&local) {
            return Some(local);
        }
        if index.get(symbol).is_some_and(|c| c.file == file) {
            return Some(symbol.into());
        }
        let mut found = Set::new();
        let mut todo = vec![file];
        let mut visited = Set::new();
        while let Some(f) = todo.pop() {
            if !visited.insert(f) {
                continue;
            }
            for (target, a, export) in self.imports.get(f).into_iter().flatten() {
                if (f == file && a != alias) || (f != file && !export) {
                    continue;
                }
                let key = format!("{target}#{name}");
                if index.contains_key(&key) {
                    found.insert(key);
                }
                if index.get(name).is_some_and(|c| &c.file == target) {
                    found.insert(name.into());
                }
                todo.push(target);
            }
        }
        if found.len() == 1 {
            return found.pop_first();
        }
        if found.is_empty()
            && index.contains_key(name)
            && alias.is_empty()
            && (index[name].file == file || !self.strict)
        {
            return Some(name.into());
        }
        None
    }
}
