use super::*;

impl<'a> Class<'a> {
    fn method(&self, name: &str) -> Option<Ts<'a>> {
        self.members()
            .into_iter()
            .find(|m| m.kind() == "method_definition" && m.get("name") == name)
    }
    fn dependency(&self, name: &str) -> Option<&'a str> {
        let p = self
            .method("constructor")?
            .field("parameters")?
            .children()
            .into_iter()
            .find(|p| p.get("pattern") == name)?;
        Some(p.get("type").trim_start_matches(':').trim())
    }
}
pub(super) fn build(idx: &Index, g: &mut Graph) {
    if idx.inputs.profile.discovery.is_some() {
        discover(idx, g);
        return;
    }
    for name in &idx.cfg.operations {
        let key = id("operation", &[&idx.service.key, "http", name]);
        let Some((class, method)) = name.split_once('.') else {
            g.issue("invalid_operation", &key);
            continue;
        };
        let Some(op) = g.nodes.get(&key).map(|v| v["properties"].clone()) else {
            g.issue("unknown_operation", &key);
            continue;
        };
        let candidates = idx
            .classes
            .iter()
            .filter(|(k, _)| k.1 == class)
            .map(|(_, c)| c)
            .collect::<Vec<_>>();
        let [controller] = candidates.as_slice() else {
            g.issue("missing_controller", &key);
            continue;
        };
        let route = controller
            .decl
            .decor("JsonController")
            .and_then(|d| d.args().first()?.literal());
        let Some(handler) = controller.method(method) else {
            g.issue("missing_handler", &key);
            continue;
        };
        let matched = handler.decorators().into_iter().any(|d| {
            let verb = d.get("function");
            controller.imports.get(verb) == Some(&"routing-controllers")
                && verb.to_uppercase() == op["method"]
                && route
                    .zip(d.args().first().and_then(|a| a.literal()))
                    .is_some_and(|(base, path)| extract::path(base, path) == op["route"])
        });
        if !matched || controller.imports.get("JsonController") != Some(&"routing-controllers") {
            let src = idx.evidence(g, controller.file, handler);
            g.diagnostics
                .push(json!({"code":"route_mismatch","item":key,"source":src}));
            continue;
        }
        let mut walk = Walk {
            idx,
            g,
            key: &key,
            stack: Set::new(),
            budget: 4096,
        };
        walk.method(controller, handler, &Trail::default(), &[]);
    }
}

#[derive(Clone, Default)]
struct Trail {
    sources: Vec<String>,
    conditional: bool,
}
impl Trail {
    fn via(&self, src: String) -> Self {
        let mut path = self.clone();
        if path.sources.last() != Some(&src) {
            path.sources.push(src)
        }
        path
    }
}
#[derive(Default, Clone)]
struct Scope<'a> {
    managers: Set<&'a str>,
    locals: Map<&'a str, Ts<'a>>,
}
struct Walk<'i, 'a> {
    idx: &'i Index<'a>,
    g: &'i mut Graph,
    key: &'i str,
    stack: Set<(String, usize)>,
    budget: usize,
}
impl<'i, 'a> Walk<'i, 'a> {
    fn issue(&mut self, code: &str, t: &Trail) {
        let d = json!({"code":code,"item":self.key,"source":t.sources.last()});
        if !self.g.diagnostics.contains(&d) {
            self.g.diagnostics.push(d)
        }
    }
    fn via(&mut self, t: &Trail, c: &Class, n: Ts) -> Trail {
        t.via(self.idx.evidence(self.g, c.file, n))
    }
    fn method(&mut self, c: &Class<'a>, m: Ts<'a>, t: &Trail, args: &[bool]) {
        let t = self.via(t, c, m);
        let k = (c.file.to_owned(), m.node.start_byte());
        if self.stack.len() >= 24 || !self.stack.insert(k.clone()) {
            self.issue("cycle_or_depth", &t);
            return;
        }
        let mut scope = Scope::default();
        if let Some(params) = m.field("parameters") {
            for (i, p) in params.children().into_iter().enumerate() {
                if args.get(i) == Some(&true)
                    && p.get("type").trim_start_matches(':').trim() == "EntityManager"
                    && c.imports.get("EntityManager") == Some(&"typeorm")
                {
                    scope.managers.insert(p.get("pattern"));
                }
            }
        }
        if let Some(body) = m.field("body") {
            self.visit(c, body, &t, &mut scope)
        }
        self.stack.remove(&k);
    }
    fn visit(&mut self, c: &Class<'a>, n: Ts<'a>, t: &Trail, scope: &mut Scope<'a>) {
        if self.budget == 0 {
            self.issue("analysis_limit", t);
            return;
        }
        self.budget -= 1;
        let mut path = t.clone();
        path.conditional |= matches!(n.kind(), "if_statement" | "ternary_expression")
            || (n.kind() == "binary_expression" && n.raw().contains("&&"));
        match n.kind() {
            "arrow_function" | "function_expression" | "function_declaration" => return,
            "variable_declarator" => {
                if let Some(value) = n.field("value").filter(|v| v.kind() == "arrow_function") {
                    scope.locals.insert(n.get("name"), value);
                }
            }
            "call_expression" => {
                let t = self.via(&path, c, n);
                self.call(c, n, &t, scope);
            }
            _ => (),
        }
        for child in n.children() {
            self.visit(c, child, &path, scope);
            if child.kind() == "return_statement" {
                break;
            }
        }
    }
    fn callback(
        &mut self,
        c: &Class<'a>,
        func: Ts<'a>,
        t: &Trail,
        scope: &Scope<'a>,
        manager: bool,
    ) {
        let mut inner = scope.clone();
        let arg = func.field("parameter").or_else(|| {
            func.field("parameters")?
                .children()
                .first()?
                .field("pattern")
        });
        if manager && let Some(param) = arg {
            inner.managers.insert(param.raw());
        }
        if let Some(body) = func.field("body") {
            self.visit(c, body, t, &mut inner)
        }
    }
    fn call(&mut self, c: &Class<'a>, call: Ts<'a>, t: &Trail, scope: &Scope<'a>) {
        let Some(f) = call.field("function") else {
            return;
        };
        let args = call.args();
        let receiver = f.get("object");
        let method = f.get("property");
        let managers: Vec<_> = args
            .iter()
            .map(|a| scope.managers.contains(a.raw()))
            .collect();
        if let Some(local) = scope.locals.get(f.raw()) {
            let mut inner = scope.clone();
            inner.locals.remove(f.raw());
            self.callback(c, *local, t, &inner, managers.first() == Some(&true));
            return;
        }
        if matches!(f.raw(), "withReadEm" | "AppDataSource.transaction") {
            let dep = if receiver.is_empty() {
                "withReadEm"
            } else {
                "AppDataSource"
            };
            let Some(file) = c
                .import_file(dep)
                .or_else(|| (!c.imports.contains_key(dep)).then(|| PathBuf::from(c.file)))
                .filter(|p| p.to_str().is_some_and(|s| self.idx.cfg.files.contains(s)))
            else {
                self.issue("unknown_manager", t);
                return;
            };
            let file = file.to_str().unwrap();
            let Some(&line) = self.idx.managers.get(&(file, dep)) else {
                self.issue("unknown_manager", t);
                return;
            };
            let path = t.via(
                self.idx
                    .inputs
                    .evidence(self.g, &self.idx.service.repo, file, line),
            );
            if let Some(func) = args.last().filter(|v| v.kind() == "arrow_function") {
                self.callback(c, *func, &path, scope, true)
            } else if let Some(local) = args.last().and_then(|v| scope.locals.get(v.raw())) {
                self.callback(c, *local, &path, scope, true)
            } else {
                self.issue("unknown_callback", &path)
            }
            return;
        }
        if method == "getMany" {
            self.builder(c, call, t, scope);
            return;
        }
        if scope.managers.contains(receiver) {
            match method {
                "createQueryBuilder" => (),
                "findOne" | "count" | "save" => self.access(c, method, &args, t),
                _ => self.issue("unsupported_access", t),
            }
            return;
        }
        if receiver == "this" || receiver.starts_with("this.") {
            if receiver == "this.log" {
                return;
            }
            let target = if receiver == "this" {
                Some(c)
            } else {
                c.dependency(&receiver[5..]).and_then(|k| {
                    self.idx
                        .symbol(c, k)
                        .and_then(|sym| self.idx.classes.get(&sym))
                })
            };
            if let Some(target) = target
                && let Some(m) = target.method(method)
            {
                self.method(target, m, t, &managers)
            } else {
                self.issue("unresolved_service", t)
            }
        } else if managers.contains(&true) {
            self.issue("unresolved_manager_call", t)
        }
    }
}

impl<'i, 'a> Walk<'i, 'a> {
    fn record(&mut self, model: &str, access: &str, t: &Trail, fields: Vec<&str>) {
        let kind = if access == "save" { "WRITES" } else { "READS" };
        let src = self.g.nodes[model]["properties"]["source"]
            .as_str()
            .unwrap();
        let proof = json!({"kind":"typeorm","access":access,"sources":t.via(src.to_owned()).sources,"fields":fields,"conditional":t.conditional});
        self.g.edge(self.key, kind, model, proof);
    }
    fn model(&mut self, c: &Class, name: &str, t: &Trail) -> Option<&'i str> {
        if let Some(key) = self
            .idx
            .symbol(c, name)
            .and_then(|sym| self.idx.models.get(&sym))
        {
            Some(key)
        } else {
            self.issue("unknown_model", t);
            None
        }
    }
    fn access(&mut self, c: &Class, method: &str, args: &[Ts], t: &Trail) {
        let Some(name) = args.first().map(|n| n.raw()) else {
            self.issue("unknown_model", t);
            return;
        };
        let Some(key) = self.model(c, name, t) else {
            return;
        };
        let opts = args.get(1);
        let fields = opts
            .and_then(|a| a.prop("where"))
            .map(|v| {
                v.children()
                    .into_iter()
                    .filter_map(|p| match p.kind() {
                        "pair" => Some(p.get("key")),
                        "shorthand_property_identifier" => Some(p.raw()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.record(key, method, t, fields);
        if method != "save"
            && let Some(opts) = opts
        {
            if opts.kind() != "object"
                || opts.children().iter().any(|a| a.kind() == "spread_element")
            {
                self.issue("dynamic_options", t)
            }
            if let Some(rel) = opts.prop("relations") {
                self.relations(self.idx.symbol(c, name).unwrap(), rel, t, 0)
            }
        }
    }
    fn relations(&mut self, name: Symbol, obj: Ts, t: &Trail, depth: usize) {
        if obj.kind() != "object" || depth > 16 {
            self.issue("dynamic_relation", t);
            return;
        }
        for pair in obj.children() {
            let prop = pair.get("key");
            let Some(value) = pair.field("value") else {
                self.issue("dynamic_relation", t);
                continue;
            };
            if value.kind() == "false" {
                continue;
            }
            if !matches!(value.kind(), "true" | "object") {
                self.issue("dynamic_relation", t);
                continue;
            }
            if let Some((target, path)) = self.related(name, prop, t)
                && value.kind() == "object"
            {
                self.relations(target, value, &path, depth + 1)
            }
        }
    }
    fn related(&mut self, name: Symbol, prop: &str, t: &Trail) -> Option<(Symbol<'a>, Trail)> {
        let c = &self.idx.classes[&name];
        let Some(n) = c.members().into_iter().find(|m| m.get("name") == prop) else {
            self.issue("unknown_relation", t);
            return None;
        };
        let path = self.via(t, c, n);
        let Some(target) = schema::relation(n) else {
            self.issue("unknown_relation", &path);
            return None;
        };
        let key = self.model(c, target, &path)?;
        if let Some(join) = n.decor("JoinTable") {
            if let Some(table) = join
                .args()
                .first()
                .and_then(|v| v.string("name"))
                .map(|table| self.idx.key(table))
                .filter(|k| self.g.nodes.contains_key(k))
            {
                self.record(&table, "joinTable", &path, vec![prop])
            } else {
                self.issue("unknown_join_table", &path)
            }
        }
        self.record(key, "relation", &path, vec![prop]);
        Some((self.idx.symbol(c, target)?, path))
    }
    fn builder(&mut self, c: &Class, call: Ts, t: &Trail, scope: &Scope) {
        let mut current = call;
        let mut joins = vec![];
        loop {
            let Some(f) = current.field("function") else {
                self.issue("dynamic_builder", t);
                return;
            };
            match f.get("property") {
                "createQueryBuilder" if scope.managers.contains(f.get("object")) => {
                    let args = current.args();
                    let Some(name) = args.first().map(|a| a.raw()) else {
                        self.issue("unknown_model", t);
                        return;
                    };
                    let Some(key) = self.model(c, name, t) else {
                        return;
                    };
                    self.record(key, "getMany", t, vec![]);
                    let Some(alias) = args.get(1).and_then(|a| a.literal()) else {
                        self.issue("dynamic_alias", t);
                        return;
                    };
                    let mut aliases = Map::from([(alias, self.idx.symbol(c, name).unwrap())]);
                    for join in joins.into_iter().rev() {
                        let join: Ts = join;
                        let args = join.args();
                        let Some((alias, prop)) = args
                            .first()
                            .and_then(|v| v.literal())
                            .and_then(|v| v.split_once('.'))
                        else {
                            self.issue("dynamic_join", t);
                            continue;
                        };
                        let Some(from) = aliases.get(alias) else {
                            self.issue("dynamic_alias", t);
                            continue;
                        };
                        let path = self.via(
                            t,
                            c,
                            join.field("function")
                                .and_then(|v| v.field("property"))
                                .unwrap_or(join),
                        );
                        if let Some((target, _)) = self.related(*from, prop, &path)
                            && let Some(a) = args.get(1).and_then(|v| v.literal())
                        {
                            aliases.insert(a, target);
                        }
                    }
                    return;
                }
                "innerJoinAndSelect" | "leftJoinAndSelect" => joins.push(current),
                "getMany" | "limit" | "orderBy" | "addOrderBy" | "where" | "andWhere" => (),
                _ => {
                    self.issue("unsupported_builder", t);
                    return;
                }
            }
            let Some(next) = f.field("object") else {
                self.issue("dynamic_builder", t);
                return;
            };
            current = next;
        }
    }
}

fn discover(idx: &Index, g: &mut Graph) {
    let mut handlers = Map::<(String, String), Vec<_>>::new();
    static PARAM: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r":\w+\([^)]*\)").unwrap());
    for c in idx.classes.values() {
        let Some(decorator) = c
            .decl
            .decor("JsonController")
            .or_else(|| c.decl.decor("Controller"))
        else {
            continue;
        };
        if c.imports.get(decorator.get("function")) != Some(&"routing-controllers") {
            continue;
        }
        let base = decorator.args();
        let Some(base) = base
            .first()
            .and_then(|d| d.literal())
            .or_else(|| base.is_empty().then_some(""))
        else {
            g.issue("dynamic_route", c.file);
            continue;
        };
        for method in c
            .members()
            .into_iter()
            .filter(|m| m.kind() == "method_definition")
        {
            for d in method.decorators() {
                let verb = d.get("function");
                if !matches!(
                    verb,
                    "Get" | "Post" | "Delete" | "Put" | "Patch" | "Head" | "Options"
                ) || c.imports.get(verb) != Some(&"routing-controllers")
                {
                    continue;
                }
                let args = d.args();
                let Some(path) = args
                    .first()
                    .and_then(|a| a.literal())
                    .or_else(|| args.is_empty().then_some(""))
                else {
                    g.issue("dynamic_route", c.file);
                    continue;
                };
                let route = extract::path(
                    &PARAM.replace_all(base, ":id"),
                    &PARAM.replace_all(path, ":id"),
                );
                handlers
                    .entry((verb.to_uppercase(), route))
                    .or_default()
                    .push((c, method));
            }
        }
    }
    for op in g
        .offers
        .clone()
        .iter()
        .filter(|o| o["service"] == idx.service.key)
    {
        let key = op["id"].as_str().unwrap();
        let prefix = idx
            .inputs
            .profile
            .discovery
            .as_ref()
            .and_then(|c| c.postgres.get(&idx.service.repo))
            .map_or("", |db| db.route_prefix.as_str());
        if extract::path(prefix, op["route"].as_str().unwrap()) != op["path"] {
            g.issue("route_prefix_mismatch", key);
            continue;
        }
        let pair = (
            op["method"].as_str().unwrap().into(),
            op["route"].as_str().unwrap().into(),
        );
        let Some(found) = handlers.remove(&pair) else {
            g.issue("missing_handler", key);
            continue;
        };
        let [(controller, handler)] = found.as_slice() else {
            g.issue("ambiguous_handler", key);
            continue;
        };
        if g.offers
            .iter()
            .filter(|o| {
                o["id"] == key
                    || (o["service"] == op["service"]
                        && o["method"] == op["method"]
                        && o["route"] == op["route"])
            })
            .count()
            != 1
        {
            g.issue("ambiguous_contract", key);
            continue;
        }
        let source = idx.evidence(g, controller.file, *handler);
        g.nodes.get_mut(key).unwrap()["properties"]["handler"] = json!(source);
        let mut walk = Walk {
            idx,
            g,
            key,
            stack: Set::new(),
            budget: 4096,
        };
        walk.method(controller, *handler, &Trail::default(), &[]);
    }
    for ((verb, path), items) in handlers {
        for (c, m) in items {
            let source = idx.evidence(g, c.file, m);
            g.diagnostics.push(json!({"code":"handler_without_contract","item":format!("{verb} {path}"),"source":source}));
        }
    }
}
