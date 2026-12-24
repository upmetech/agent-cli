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
#[derive(Serialize, Deserialize)]
struct MemberSpan {
    range: std::ops::Range<usize>,
    line: usize,
    ignored: Vec<std::ops::Range<usize>>,
}
impl MemberSpan {
    fn new(node: tree_sitter::Node) -> Self {
        let mut ignored = vec![];
        let mut pending = vec![node];
        while let Some(n) = pending.pop() {
            if matches!(
                n.kind(),
                "comment" | "documentation_comment" | "string_literal"
            ) {
                ignored.push(n.start_byte() - node.start_byte()..n.end_byte() - node.start_byte());
            } else {
                let mut cursor = n.walk();
                pending.extend(n.named_children(&mut cursor));
            }
        }
        Self {
            range: node.byte_range(),
            line: node.start_position().row + 1,
            ignored,
        }
    }
    fn code(&self, raw: &str) -> String {
        let mut bytes = raw.as_bytes()[self.range.clone()].to_vec();
        for range in &self.ignored {
            for b in &mut bytes[range.clone()] {
                if *b != b'\n' {
                    *b = b' '
                }
            }
        }
        String::from_utf8(bytes).unwrap()
    }
}
#[derive(Serialize, Deserialize)]
struct Declaration {
    name: String,
    base: std::ops::Range<usize>,
    line: usize,
    members: Vec<MemberSpan>,
}
fn declarations(parser: &mut tree_sitter::Parser, raw: &str) -> (bool, Vec<Declaration>) {
    let Some(tree) = parser.parse(raw, None) else {
        return (true, vec![]);
    };
    let root = tree.root_node();
    let mut cur = root.walk();
    let mut out = vec![];
    for node in root
        .named_children(&mut cur)
        .filter(|n| n.kind() == "class_declaration")
    {
        let (Some(name), Some(body)) = (child(node, "identifier"), child(node, "class_body"))
        else {
            continue;
        };
        let members = body
            .named_children(&mut body.walk())
            .filter(|n| n.kind() == "member_declaration")
            .map(MemberSpan::new)
            .collect();
        out.push(Declaration {
            name: raw[name.byte_range()].into(),
            base: node.start_byte()..body.start_byte(),
            line: node.start_position().row + 1,
            members,
        });
    }
    (root.has_error(), out)
}
struct Member {
    code: String,
    body: String,
    line: usize,
}
mod drift;
mod libraries;
mod routes;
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
fn index(i: &Inputs, files: &Map<String, String>, g: &mut Graph) -> Index {
    let mut classes = Index::new();
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_dart::LANGUAGE.into())
        .expect("Dart grammar ABI");
    let mut duplicates = Set::new();
    for (file, raw) in files.iter().filter(|(k, _)| k.ends_with(".dart")) {
        let (err, decls) = i
            .cache
            .borrow_mut()
            .memo(file, "dart", || declarations(&mut parser, raw));
        if err {
            g.issue("partial_parse", file)
        }
        for node in decls {
            let name = node.name.as_str();
            let mut cl = Class {
                members: vec![],
                file: file.clone(),
                line: node.line,
                base: raw[node.base].to_string(),
                methods: Map::new(),
                fields: Map::new(),
                handlers: Map::new(),
            };
            for m in node.members {
                let text =
                    rx!(r"(?m)//[^\n]*|(?s:/\*.*?\*/)").replace_all(&raw[m.range.clone()], "");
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
                        code: m.code(raw),
                        line: m.line,
                    },
                );
            }
            if let Some(old) = classes.remove(name) {
                duplicates.insert(name.to_owned());
                classes.insert(format!("{}#{name}", old.file), old);
            }
            let symbol = if duplicates.contains(name) {
                format!("{file}#{name}")
            } else {
                name.to_owned()
            };
            classes.insert(symbol, cl);
        }
    }
    classes
}
pub(super) fn discover(i: &Inputs, k: &str, g: &mut Graph) {
    let Some(config) = &i.profile.discovery else {
        return;
    };
    let files = &i.files[k];
    for (manifest, body) in files {
        let Some(prefix) = manifest.strip_suffix("pubspec.yaml") else {
            continue;
        };
        if !body.contains("flutter:") {
            continue;
        }
        let settings = config.applications.get(k);
        let name = settings.map_or(k, |a| &a.key);
        let app = App {
            key: if prefix.is_empty() {
                name.into()
            } else {
                format!("{name}/{}", prefix.trim_end_matches('/'))
            },
            repo: k.into(),
            provider: settings.map_or_else(String::new, |a| a.provider.clone()),
            contract: String::new(),
            files: files
                .keys()
                .filter(|f| f.starts_with(&format!("{prefix}lib/")) && f.ends_with(".dart"))
                .cloned()
                .collect(),
        };
        extract_app(i, &app, g);
    }
}
fn reachable(cl: &Class) -> Set<&str> {
    let mut names = Set::new();
    let mut pending = vec![
        "build",
        "initState",
        "didChangeDependencies",
        "didUpdateWidget",
        "dispose",
        "activate",
        "deactivate",
    ];
    while let Some(name) = pending.pop() {
        if !names.insert(name) {
            continue;
        }
        if let Some(m) = cl.methods.get(name) {
            for ident in rx!(r"\b\w+\b").find_iter(&m.code) {
                if let Some((key, _)) = cl.methods.get_key_value(ident.as_str()) {
                    pending.push(key.as_str());
                }
            }
        }
    }
    names
}
fn widgets<'a>(index: &'a Index, root: &'a Class, name: &str) -> Vec<&'a Class> {
    let mut out = vec![];
    let mut pending = vec![(root, name.to_owned())];
    let mut visited = Set::new();
    while let Some((widget, n)) = pending.pop() {
        if !visited.insert(n.clone()) {
            continue;
        }
        let state = format!("State<{n}>");
        let cl = index
            .values()
            .find(|c| c.file == widget.file && c.base.contains(&state))
            .unwrap_or(widget);
        out.push(cl);
        for m in reachable(cl)
            .into_iter()
            .filter_map(|name| cl.methods.get(name))
        {
            for sub in rx!(r"\b(_\w+)\s*\(").captures_iter(&m.code) {
                let name = &sub[1];
                if let Some(child) = index
                    .get(name)
                    .or_else(|| index.get(&format!("{}#{name}", cl.file)))
                    && child.file == cl.file
                    && child.base.contains("Widget")
                {
                    pending.push((child, name.to_owned()))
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
    let index = index(i, &scoped, g);
    let auto = i.profile.discovery.is_some();
    let prefix = a
        .files
        .first()
        .and_then(|f| f.split_once("lib/"))
        .map_or("", |x| x.0);
    let package = files.get(&format!("{prefix}pubspec.yaml")).and_then(|raw| {
        rx!(r"(?m)^name:\s*([\w-]+)")
            .captures(raw)?
            .get(1)
            .map(|p| p.as_str())
    });
    let libs = libraries::Libraries::new(&scoped, auto, package);
    let mut catalog = routes::discover(i, a, &scoped, &index, &libs, g);
    if !auto {
        for c in index.values() {
            if let Some(m) = rx!(r"\bState\s*<\s*(\w+)\s*>").captures(&c.base)
                && index.contains_key(&m[1])
            {
                catalog.entry(m[1].into()).or_default();
            }
        }
    }
    let mut api = vec![];
    for (file, raw) in files {
        if file == &a.contract
            || (auto
                && matches!(file.rsplit('.').next(), Some("json" | "yaml" | "yml"))
                && raw.contains("paths")
                && (raw.contains("openapi") || raw.contains("swagger")))
        {
            for mut op in extract::cached_routes(i, raw, file, files, g) {
                op["contract"] = json!(file);
                api.push(op);
            }
        }
    }
    let ctx = Context {
        local: drift::schema(i, a, &index, g),
        inputs: i,
        app: a,
        index: &index,
        libs: &libs,
        api: &api,
    };
    for (symbol, registration) in catalog {
        let widget = &index[&symbol];
        let screen = symbol.rsplit('#').next().unwrap();
        let key = id("screen", &[&a.key, &widget.file, screen]);
        let src = i.evidence(g, &a.repo, &widget.file, widget.line);
        g.node(
            &key,
            "Screen",
            json!({"class":screen,"routes":registration.paths,"registrations":registration.proofs,"source":src}),
        );
        for cl in widgets(&index, widget, screen) {
            let live = reachable(cl);
            for (method, m) in &cl.methods {
                if auto && !live.contains(method.as_str()) {
                    continue;
                }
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
                    let Some(receiver) = receiver.or_else(|| {
                        rx!(r"read<(\w+)>\(\)\.\s*$")
                            .captures(prefix)
                            .map(|c| c[1].to_owned())
                    }) else {
                        continue;
                    };
                    let Some(receiver) = libs.resolve(&index, &cl.file, &receiver) else {
                        if receiver.ends_with("Bloc") {
                            g.issue("unresolved_handler", &key)
                        }
                        continue;
                    };
                    if !index
                        .get(&receiver)
                        .is_some_and(|v| v.handlers.contains_key(name))
                    {
                        if receiver.ends_with("Bloc") {
                            g.issue("unresolved_handler", if auto { &key } else { name })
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
                        m.line + prefix.bytes().filter(|b| *b == b'\n').count(),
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
                for cap in rx!(r"(?:\b(?:getIt<)?(\w+Cubit)>?\s*\([^()]*\)\s*\.\.|\bread<(\w+Cubit)>\(\)\.)\s*(\w+)\(").captures_iter(&m.code){
 let prefix=&m.code[..cap.get(0).unwrap().start()];
 let class=cap.get(1).or_else(||cap.get(2)).unwrap().as_str();
 let trigger=rx!(r"\b(on\w+|create)\s*:").captures_iter(prefix).last().map_or(method.as_str(),|c|c.get(1).unwrap().as_str());
 let action=id("action",&[&a.key,&widget.file,screen,trigger,class,&cap[3]]);
 g.node(&action,"Action",json!({"trigger":trigger,"method":cap[3],"receiver":class}));
 let src=i.evidence(g,&a.repo,&cl.file,m.line+prefix.bytes().filter(|b|*b==b'\n').count());
 g.edge(&key,"CONTAINS",&action,json!({"source":src}));
 if let Some(target)=libs.resolve(&index,&cl.file,class){
 ctx.walk(g,&action,&target,&cap[3],vec![],&mut Set::new());
 }else{g.issue("unresolved_class",&action)}
 }
            }
        }
    }
}
struct Context<'a> {
    local: Map<String, drift::Local>,
    inputs: &'a Inputs,
    app: &'a App,
    index: &'a Index,
    libs: &'a libraries::Libraries,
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
            g.issue(
                "unresolved_class",
                if self.inputs.profile.discovery.is_some() {
                    action
                } else {
                    class
                },
            );
            return;
        };
        let Some(m) = cl.methods.get(method) else {
            g.issue(
                "unresolved_method",
                if self.inputs.profile.discovery.is_some() {
                    action
                } else {
                    method
                },
            );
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
                    op["contract"].as_str().unwrap(),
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
            for db in self
                .local
                .values()
                .filter(|db| db.daos.values().any(|name| name == class))
            {
                db.access(g, action, body, &chain);
            }
        }
        let mut receivers = cl.fields.clone();
        for alias in rx!(r"\bfinal\s+(\w+)\s*=\s*(\w+)\s*;").captures_iter(body) {
            if let Some(ty) = cl.fields.get(&alias[2]) {
                receivers.insert(alias[1].into(), ty.clone());
            }
        }
        for cap in rx!(r"\b(\w+)\s*\.\s*(\w+Dao)\s*\.\s*(\w+)\s*\(").captures_iter(body) {
            if let Some(dao) = receivers
                .get(&cap[1])
                .and_then(|db| self.local.get(db))
                .and_then(|db| db.daos.get(&cap[2]))
            {
                let mut trail = chain.clone();
                let offset = cap.get(0).unwrap().start();
                trail.push(self.inputs.evidence(
                    g,
                    &self.app.repo,
                    &cl.file,
                    m.line + body[..offset].bytes().filter(|b| *b == b'\n').count(),
                ));
                let before = body[..offset].trim_end();
                let key = body[cap.get(0).unwrap().end()..]
                    .trim_start()
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .next()
                    .unwrap();
                let old = g
                    .edges
                    .values()
                    .filter(|e| e["from"] == action)
                    .map(|e| {
                        (
                            e["id"].clone().to_string(),
                            e["proofs"].as_array().unwrap().len(),
                        )
                    })
                    .collect::<Map<_, _>>();
                self.walk(g, action, dao, &cap[3], trail, seen);
                if self.inputs.profile.discovery.is_some()
                    && (before.contains("if (") || before.contains("try {"))
                {
                    for e in g.edges.values_mut().filter(|e| {
                        e["from"] == action
                            && e["to"].as_str().is_some_and(|s| s.starts_with("model:"))
                    }) {
                        let skip = old.get(&e["id"].to_string()).copied().unwrap_or_default();
                        for p in e["proofs"].as_array_mut().unwrap().iter_mut().skip(skip) {
                            p["conditional"] = json!(true);
                            p["argument"] = json!(key);
                        }
                    }
                }
            } else {
                g.issue(
                    "unresolved_dao",
                    if self.inputs.profile.discovery.is_some() {
                        action
                    } else {
                        &cap[2]
                    },
                )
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
            if let Some(target) = self.libs.resolve(self.index, &cl.file, target) {
                self.walk(g, action, &target, &c[2], chain.clone(), seen);
            } else if target.ends_with("Repository") || target.ends_with("Provider") {
                g.issue(
                    "unresolved_class",
                    if self.inputs.profile.discovery.is_some() {
                        action
                    } else {
                        target
                    },
                )
            }
        }
    }
}
