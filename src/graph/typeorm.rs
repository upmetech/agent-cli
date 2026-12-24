use super::{inputs::Inputs, *};
use tree_sitter::Node;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    pub database: String,
    pub schema: String,
    pub naming: String,
    pub files: Set<String>,
    pub operations: Set<String>,
}
#[derive(Clone, Copy)]
struct Ts<'a> {
    node: Node<'a>,
    text: &'a str,
}
impl<'a> Ts<'a> {
    fn wrap(self, node: Node<'a>) -> Self {
        Self { node, ..self }
    }
    fn kind(self) -> &'a str {
        self.node.kind()
    }
    fn raw(self) -> &'a str {
        &self.text[self.node.byte_range()]
    }
    fn line(self) -> usize {
        self.node.start_position().row + 1
    }
    fn field(self, key: &str) -> Option<Self> {
        self.node.child_by_field_name(key).map(|n| self.wrap(n))
    }
    fn get(self, key: &str) -> &'a str {
        self.field(key).map_or("", Self::raw)
    }
    fn children(self) -> Vec<Self> {
        self.node
            .named_children(&mut self.node.walk())
            .filter(|n| n.kind() != "comment")
            .map(|n| self.wrap(n))
            .collect()
    }
    fn literal(self) -> Option<&'a str> {
        if self.kind() == "string" && self.raw().len() >= 2 {
            Some(&self.raw()[1..self.raw().len() - 1])
        } else {
            None
        }
    }
    fn prop(self, key: &str) -> Option<Self> {
        self.children()
            .into_iter()
            .find(|p| p.kind() == "pair" && p.get("key").trim_matches(['\'', '"']) == key)?
            .field("value")
    }
    fn string(self, key: &str) -> Option<&'a str> {
        self.prop(key)?.literal()
    }
    fn args(self) -> Vec<Self> {
        self.field("arguments")
            .map_or_else(Vec::new, Self::children)
    }
    fn decorators(self) -> Vec<Self> {
        let mut nodes = self.children();
        if self.kind() == "class_declaration"
            && let Some(n) = self
                .node
                .parent()
                .filter(|n| n.kind() == "export_statement")
        {
            nodes.extend(self.wrap(n).children())
        }
        let mut prev = self.node.prev_named_sibling();
        while let Some(n) = prev.filter(|n| matches!(n.kind(), "decorator" | "comment")) {
            nodes.push(self.wrap(n));
            prev = n.prev_named_sibling()
        }
        nodes
            .into_iter()
            .filter(|d| d.kind() == "decorator")
            .filter_map(|d| d.children().first().copied())
            .collect()
    }
    fn decor(self, key: &str) -> Option<Self> {
        self.decorators()
            .into_iter()
            .find(|d| d.get("function") == key)
    }
}
type Symbol<'a> = (&'a str, &'a str);
struct Class<'a> {
    aliases: Map<String, PathBuf>,
    file: &'a str,
    decl: Ts<'a>,
    imports: Map<&'a str, &'a str>,
}
impl<'a> Class<'a> {
    fn members(&self) -> Vec<Ts<'a>> {
        self.decl.field("body").map_or_else(Vec::new, Ts::children)
    }
    fn import_file(&self, name: &str) -> Option<PathBuf> {
        if let Some(path) = self.aliases.get(name) {
            return Some(path.clone());
        }
        let path = self.imports.get(name).filter(|p| p.starts_with('.'))?;
        let mut full = PathBuf::from(self.file);
        full.pop();
        for part in Path::new(path).components() {
            match part {
                std::path::Component::ParentDir => {
                    if !full.pop() {
                        return None;
                    }
                }
                std::path::Component::Normal(p) => full.push(p),
                std::path::Component::CurDir => (),
                _ => return None,
            }
        }
        Some(full.with_extension("ts"))
    }
}
struct Index<'a> {
    inputs: &'a Inputs,
    service: &'a Service,
    cfg: &'a Config,
    classes: Map<Symbol<'a>, Class<'a>>,
    managers: Map<(&'a str, &'a str), usize>,
    models: Map<Symbol<'a>, String>,
}
impl<'a> Index<'a> {
    fn symbol(&self, c: &Class, name: &str) -> Option<Symbol<'a>> {
        let path = c.import_file(name);
        let file = if c.imports.contains_key(name) {
            path.as_ref()?.to_str()?
        } else {
            c.file
        };
        self.classes
            .keys()
            .copied()
            .find(|k| Path::new(k.0) == Path::new(file.trim_start_matches("./")) && k.1 == name)
    }
    fn evidence(&self, g: &mut Graph, file: &str, n: Ts) -> String {
        self.inputs.evidence(g, &self.service.repo, file, n.line())
    }
    fn key(&self, name: &str) -> String {
        id(
            "model",
            &["postgres", &self.cfg.database, &self.cfg.schema, name],
        )
    }
}
pub(super) fn extract(i: &Inputs, s: &Service, cfg: &Config, g: &mut Graph) {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
        .expect("typescript grammar");
    let mut trees = vec![];
    for file in &cfg.files {
        let Some(text) = i.files[&s.repo].get(file) else {
            g.issue("missing_source", file);
            continue;
        };
        i.cache.borrow_mut().parsed.insert(file.clone());
        let Some(tree) = parser.parse(text, None) else {
            g.issue("parse_error", file);
            continue;
        };
        if tree.root_node().has_error() {
            g.issue("parse_error", file);
            continue;
        }
        trees.push((file.as_str(), text.as_str(), tree));
    }
    let mut idx = Index {
        inputs: i,
        service: s,
        cfg,
        classes: Map::new(),
        managers: Map::new(),
        models: Map::new(),
    };
    let mut conflicts = Set::new();
    let mut wrappers = vec![];
    for (file, text, tree) in &trees {
        let root = Ts {
            node: tree.root_node(),
            text,
        };
        let mut imports = Map::new();
        let mut ambiguous = Set::new();
        for n in root
            .children()
            .into_iter()
            .filter(|n| n.kind() == "import_statement")
        {
            if let Some(module) = n.field("source").and_then(Ts::literal) {
                for item in n
                    .children()
                    .into_iter()
                    .flat_map(Ts::children)
                    .flat_map(Ts::children)
                    .filter(|n| n.kind() == "import_specifier")
                {
                    let name = item.field("alias").map_or(item.get("name"), Ts::raw);
                    if item.field("alias").is_some() || imports.insert(name, module).is_some() {
                        ambiguous.insert(name);
                    }
                }
            }
        }
        // Unsupported aliases and collisions must not resolve by import order.
        for name in ambiguous {
            imports.remove(name);
        }
        let mut aliases = Map::new();
        if let Some((config, base)) = Path::new(file).ancestors().skip(1).find_map(|dir| {
            let text = i.files[&s.repo].get(dir.join("tsconfig.json").to_str()?)?;
            let cfg = serde_json::from_str::<Value>(text).ok()?;
            Some((cfg, dir))
        }) {
            let options = &config["compilerOptions"];
            if let Some(paths) = options["paths"].as_object() {
                for (pattern, values) in paths {
                    let Some([replacement]) = values.as_array().map(Vec::as_slice) else {
                        continue;
                    };
                    let Some(replacement) = replacement.as_str() else {
                        continue;
                    };
                    for (name, module) in &imports {
                        let Some(tail) = module.strip_prefix(pattern.trim_end_matches('*')) else {
                            continue;
                        };
                        if !pattern.ends_with('*') && !tail.is_empty() {
                            continue;
                        }
                        let path = base
                            .join(options["baseUrl"].as_str().unwrap_or("."))
                            .join(replacement.replace('*', tail))
                            .with_extension("ts");
                        aliases.insert(name.to_string(), path);
                    }
                }
            }
        }
        for n in root.children() {
            let decl = n.field("declaration").unwrap_or(n);
            if n.kind() == "export_statement" && decl.kind() == "lexical_declaration" {
                for var in decl.children() {
                    let name = var.get("name");
                    if name == "AppDataSource"
                        && imports.get("DataSource") == Some(&"typeorm")
                        && (var.get("type").trim_start_matches(':').trim() == "DataSource"
                            || var.field("value").is_some_and(|v| {
                                v.kind() == "new_expression" && v.get("constructor") == "DataSource"
                            }))
                    {
                        idx.managers.insert((file, name), var.line());
                    }
                    if name == "withReadEm"
                        && let Some(func) = var.field("value")
                        && let Some(body) =
                            func.field("body").filter(|n| n.kind() == "call_expression")
                    {
                        let param = func.field("parameter").or_else(|| {
                            func.field("parameters")?
                                .children()
                                .first()?
                                .field("pattern")
                        });
                        if param.is_some_and(|p| p.raw() == body.get("function"))
                            && body
                                .args()
                                .first()
                                .is_some_and(|a| a.raw() == "AppDataSource.manager")
                        {
                            let module = Class {
                                file,
                                decl,
                                imports: imports.clone(),
                                aliases: aliases.clone(),
                            };
                            let provider = if imports.contains_key("AppDataSource") {
                                module.import_file("AppDataSource")
                            } else {
                                Some(PathBuf::from(file))
                            };
                            wrappers.push((*file, var.line(), provider));
                        }
                    }
                }
            }
            if decl.kind() != "class_declaration" {
                continue;
            }
            let name = decl.get("name");
            if idx
                .classes
                .insert(
                    (*file, name),
                    Class {
                        file,
                        decl,
                        imports: imports.clone(),
                        aliases: aliases.clone(),
                    },
                )
                .is_some()
            {
                conflicts.insert((*file, name));
            }
        }
    }
    for (file, line, provider) in wrappers {
        if provider
            .as_deref()
            .and_then(Path::to_str)
            .is_some_and(|f| idx.managers.contains_key(&(f, "AppDataSource")))
        {
            idx.managers.insert((file, "withReadEm"), line);
        }
    }
    for k in conflicts {
        idx.classes.remove(&k);
        g.issue("ambiguous_class", k.1);
    }
    schema::build(&mut idx, g);
    operations::build(&idx, g);
}
mod schema;

mod operations;

pub(super) fn discover(i: &Inputs, s: &Service, g: &mut Graph) {
    let Some(config) = &i.profile.discovery else {
        return;
    };
    let files = &i.files[&s.repo];
    let prefix = s
        .key
        .split_once('/')
        .map_or(String::new(), |(_, dir)| format!("{dir}/"));
    let sources = files
        .keys()
        .filter(|f| {
            f.starts_with(&prefix)
                && f.ends_with(".ts")
                && !f[prefix.len()..].match_indices('/').any(|(n, _)| {
                    files.contains_key(&format!(
                        "{}{}package.json",
                        prefix,
                        &f[prefix.len()..=prefix.len() + n]
                    ))
                })
        })
        .cloned()
        .collect::<Set<_>>();
    if !sources.iter().any(|f| files[f].contains("typeorm")) {
        return;
    }
    let settings = config.postgres.get(&s.repo);
    let cfg = Config {
        files: sources,
        operations: Set::new(),
        schema: settings.map_or("public", |c| &c.schema).into(),
        naming: "default".into(),
        database: settings
            .filter(|_| prefix.is_empty())
            .map_or(&s.key, |c| &c.database)
            .clone(),
    };
    extract(i, s, &cfg, g);
}
