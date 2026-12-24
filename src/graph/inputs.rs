use super::*;
pub(super) const ANALYZER_VERSION: u32 = 14;
use crate::config::{self, Repo};
use std::process::Command;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    repositories: Vec<Repo>,
    #[serde(rename = "template")]
    _template: Option<config::Template>,
}
pub struct Inputs {
    pub cache: std::cell::RefCell<cache::Files>,
    pub profile: Profile,
    pub files: Map<String, Map<String, String>>,
    pub meta: Map<String, Value>,
    pub view: String,
    pub snapshot: String,
    pub inventory: Value,
    pub issues: Vec<String>,
}
impl Inputs {
    pub fn evidence(&self, g: &mut Graph, repo: &str, path: &str, line: usize) -> String {
        let key = id("source", &[repo, path, &line.to_string()]);
        g.evidence.entry(key.clone()).or_insert_with(||json!({"repo":repo,"file":path,"line":line,"endLine":line,"revision":self.meta[repo]["head"],"digest":self.meta[repo]["files"][path],"dirty":self.meta[repo]["dirty"][path],"analyzerVersion":ANALYZER_VERSION}));
        key
    }
}
pub fn safe(root: &Path, path: &Path) -> Result<PathBuf> {
    let rel = if path.is_absolute() {
        path.strip_prefix(root).context("invalid_path")?
    } else {
        path
    };
    let mut p = root.to_owned();
    for c in rel.components() {
        ensure!(matches!(c, std::path::Component::Normal(_)), "invalid_path");
        p.push(c);
        ensure!(!p.is_symlink(), "invalid_path");
    }
    Ok(p)
}
fn git(p: &Path, args: &[&str]) -> Result<String> {
    let o = Command::new("git")
        .current_dir(p)
        .args(["-c", "core.fsmonitor=false", "--no-optional-locks"])
        .args(args)
        .output()?;
    ensure!(o.status.success(), "invalid_checkout");
    Ok(String::from_utf8(o.stdout)?
        .trim_end_matches('\n')
        .to_owned())
}
fn read(p: &Path) -> Result<String> {
    fs::read_to_string(p).context("invalid_path")
}
fn fallback(root: &Path) -> Result<PathBuf> {
    let name = root.file_name().context("invalid_registry")?;
    safe(root, &Path::new("src").join(name).join("agent.toml"))
}
fn inventory(root: &Path, a: &GraphArgs) -> Result<(Vec<Repo>, PathBuf)> {
    let main = safe(root, Path::new("agent.toml"))?;
    let canonical = if main.exists() {
        Some(
            config::parse(&read(&main)?)
                .context("invalid_registry")?
                .repositories,
        )
    } else {
        None
    };
    let auto = a.registry.is_none() && canonical.is_none();
    let default = if auto { Some(fallback(root)?) } else { None };
    let (mut repos, file) = if let Some(file) = a.registry.as_ref().or(default.as_ref()) {
        let f = safe(root, file)?;
        let mut r: Registry = config::decode(&read(&f)?).context("invalid_registry")?;
        r.repositories.sort();
        ensure!(
            canonical.is_none_or(|v| v == r.repositories),
            "registry_mismatch"
        );
        (r.repositories, f)
    } else {
        (canonical.context("invalid_registry")?, main)
    };
    repos.sort();
    let mut names = Set::new();
    let mut urls = Set::new();
    for r in &repos {
        ensure!(
            config::name_ok(&r.name)
                && config::slug(&r.url).is_ok()
                && names.insert(r.name.to_lowercase())
                && urls.insert(r.url.to_lowercase()),
            "invalid_registry"
        )
    }
    if auto {
        let record = repos
            .iter()
            .find(|r| Some(std::ffi::OsStr::new(&r.name)) == root.file_name())
            .context("invalid_registry")?;
        checkout(root, record, &Map::new())?;
        ensure!(
            safe(root, &file.with_file_name("graph.toml"))?.is_file(),
            "invalid_profile"
        );
    }
    Ok((repos, file))
}
fn checkout(root: &Path, r: &Repo, overrides: &Map<String, PathBuf>) -> Result<PathBuf> {
    let base = safe(root, &Path::new("src").join(&r.name))?;
    ensure!(
        base.join(".git").exists() && !base.join(".git").is_symlink(),
        "invalid_checkout"
    );
    let p = if let Some(path) = overrides.get(&r.name) {
        let p = safe(root, path)?;
        ensure!(
            p.starts_with(root.join("src/worktrees"))
                && git(&base, &["worktree", "list", "--porcelain"])?
                    .lines()
                    .any(|l| l == format!("worktree {}", p.display())),
            "invalid_checkout"
        );
        let common = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
        ensure!(
            git(&p, &common)? == git(&base, &common)?,
            "invalid_checkout"
        );
        p
    } else {
        base
    };
    let origin = git(&p, &["config", "--get", "remote.origin.url"])?;
    ensure!(
        origin
            .trim_end_matches(".git")
            .replace("git@github.com:", "https://github.com/")
            .eq_ignore_ascii_case(&r.url),
        "invalid_origin"
    );
    Ok(p)
}
fn yaml(raw: &str) -> Result<Value> {
    serde_yaml::from_str(raw).map_err(|_| anyhow::anyhow!("invalid_profile"))
}
pub fn capture(root: &Path, a: &GraphArgs) -> Result<Inputs> {
    let (repos, reg) = inventory(root, a)?;
    let mut cfg = safe(
        root,
        &a.config
            .clone()
            .unwrap_or_else(|| reg.with_file_name("graph.toml")),
    )?;
    if !cfg.exists() && a.config.is_none() && reg == root.join("agent.toml") {
        let secondary = fallback(root)?;
        if secondary.exists() {
            let mut other: Registry =
                config::decode(&read(&secondary)?).context("invalid_registry")?;
            other.repositories.sort();
            ensure!(other.repositories == repos, "registry_mismatch");
            checkout(
                root,
                repos
                    .iter()
                    .find(|r| Some(std::ffi::OsStr::new(&r.name)) == root.file_name())
                    .context("invalid_registry")?,
                &Map::new(),
            )?;
            cfg = safe(root, &secondary.with_file_name("graph.toml"))?;
        }
    }
    let mut raw = read(&cfg)?;
    let mut profile: Profile = config::decode(&raw).context("invalid_profile")?;
    let mut inventory = discovery::prepare(root, &repos, &cfg, &mut raw, &mut profile)?;
    let auto = profile.discovery.is_some();
    let mut selected = Map::<String, Set<String>>::new();
    let mut keys = Set::new();
    for s in &profile.services {
        ensure!(
            config::name_ok(&s.key)
                && keys.insert(&s.key)
                && (s.clients.is_empty() || s.generator.is_some())
                && !s.contracts.is_empty(),
            "invalid_profile"
        );
        let paths = selected.entry(s.repo.clone()).or_default();
        paths.extend(s.contracts.clone());
        paths.extend(s.generator.clone());
        if let Some(pg) = &s.typeorm {
            ensure!(
                config::name_ok(&pg.database)
                    && config::name_ok(&pg.schema)
                    && pg.naming == "default"
                    && !pg.files.is_empty()
                    && pg.files.iter().all(|f| f.ends_with(".ts")),
                "invalid_profile"
            );
            paths.extend(pg.files.clone());
        }
    }
    for service in &profile.services {
        ensure!(
            service.clients.values().all(|target| keys.contains(target)),
            "invalid_profile"
        );
    }
    for app in &profile.applications {
        ensure!(
            keys.contains(&app.provider) && config::name_ok(&app.key) && keys.insert(&app.key),
            "invalid_profile"
        );
        let paths = selected.entry(app.repo.clone()).or_default();
        paths.extend(app.files.clone());
        paths.insert(app.contract.clone());
    }
    for c in &profile.calls {
        ensure!(
            !c.reason.trim().is_empty() && !c.sources.is_empty(),
            "invalid_profile"
        );
        for src in &c.sources {
            selected
                .entry(src.repo.clone())
                .or_default()
                .insert(src.file.clone());
        }
    }
    let mut overrides = Map::new();
    for v in &a.checkout {
        let (k, p) = v.split_once('=').context("invalid_checkout")?;
        ensure!(
            overrides.insert(k.to_owned(), PathBuf::from(p)).is_none(),
            "invalid_checkout"
        )
    }
    let mut meta = Map::new();
    let mut files = Map::new();
    let mut issues = vec![];
    for r in &repos {
        let k = &r.name;
        if let Some(c) = &profile.discovery {
            if let Some(role) = c.roles.get(k).filter(|r| *r != "client") {
                inventory["repositories"][k] = json!({"status":"excluded","reason":role});
                continue;
            }
            if !safe(root, &Path::new("src").join(k))?.exists() {
                selected.remove(k);
                inventory["repositories"][k] = json!({"status":"missing"});
                issues.push(k.clone());
                continue;
            }
            selected.entry(k.clone()).or_default();
        }
        let Some(paths) = selected.get_mut(k) else {
            if !profile
                .excluded
                .get(k)
                .is_some_and(|s| !s.trim().is_empty())
            {
                issues.push(k.clone())
            }
            continue;
        };
        ensure!(!profile.excluded.contains_key(k), "invalid_profile");
        let base = checkout(root, r, &overrides)?;
        let head = git(&base, &["rev-parse", "HEAD"])?;
        let allowed = git(
            &base,
            &[
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ],
        )?
        .split('\0')
        .map(String::from)
        .collect::<Set<_>>();
        if auto {
            paths.extend(discovery::inventory::scan(&base, &allowed, &mut issues, k)?);
            let status = if paths.is_empty() {
                issues.push(format!("{k}:unsupported"));
                "unsupported"
            } else {
                "indexed"
            };
            inventory["repositories"][k] = json!({"status":status,"files":paths.len()});
        }
        let tracked = git(&base, &["ls-tree", "-r", "-z", "HEAD"])?
            .split('\0')
            .filter_map(|s| {
                let (m, path) = s.split_once('\t')?;
                Some((path.to_owned(), m.split_whitespace().last()?.to_owned()))
            })
            .collect::<Map<_, _>>();
        let mut content = Map::new();
        let mut hashes = Map::new();

        while let Some(file) = paths.pop_first() {
            if content.contains_key(&file) {
                continue;
            }
            let path = safe(&base, Path::new(&file))?;
            ensure!(
                matches!(
                    path.extension().and_then(|v| v.to_str()),
                    Some("yaml" | "yml" | "json" | "dart" | "go" | "ts" | "rs" | "mod")
                ) && !file.split('/').any(|v| matches!(
                    v,
                    "vendor" | "build" | "test" | "tests" | ".git"
                ) || v.starts_with(".env")),
                "invalid_path"
            );
            if !allowed.contains(&file) || !path.is_file() {
                issues.push(format!("{k}/{file}"));
                continue;
            }
            let body = read(&path)?;
            if let Some(s) = profile
                .services
                .iter()
                .find(|s| s.repo == *k && s.generator.as_ref() == Some(&file))
            {
                let data = yaml(&body)?;
                for client in s.clients.keys() {
                    if let Some(p) = data["clients"][client].as_str() {
                        paths.insert(p.into());
                    }
                }
            }
            if !auto
                && matches!(
                    path.extension().and_then(|v| v.to_str()),
                    Some("yaml" | "yml" | "json")
                )
                && let Ok(v) = yaml(&body)
            {
                collect_refs(&v, &file, paths);
            }
            hashes.insert(file.clone(), hash(&body));
            content.insert(file, body);
        }
        let dirty = discovery::inventory::dirty(&base, &content, &tracked)?;
        meta.insert(k.clone(),json!({"checkout":base.strip_prefix(root)?,"head":head,"files":hashes,"dirty":dirty,"profile":hash(&raw),"analyzerVersion":ANALYZER_VERSION}));
        files.insert(k.clone(), content);
    }
    ensure!(
        selected.len() == files.len()
            && overrides.keys().all(|k| files.contains_key(k))
            && profile
                .excluded
                .keys()
                .all(|k| repos.iter().any(|r| r.name == *k)),
        "invalid_profile"
    );
    let view = hash(format!("{root:?}{overrides:?}{cfg:?}{reg:?}"));
    let snapshot = hash(format!(
        "{view}{meta:?}{repos:?}{issues:?}{inventory}{}",
        hash(&raw)
    ));
    Ok(Inputs {
        cache: Default::default(),
        profile,
        files,
        meta,
        view,
        snapshot,
        inventory,
        issues,
    })
}
fn collect_refs(v: &Value, file: &str, paths: &mut Set<String>) {
    match v {
        Value::Array(a) => {
            for x in a {
                collect_refs(x, file, paths)
            }
        }
        Value::Object(o) => {
            if let Some(r) = v["$ref"].as_str() {
                let p = r.split('#').next().unwrap();
                if !p.is_empty() && !p.contains(':') && !p.starts_with('/') && !p.contains("..") {
                    paths.insert(
                        Path::new(file)
                            .parent()
                            .unwrap()
                            .join(p)
                            .to_string_lossy()
                            .to_string(),
                    );
                }
            }
            for x in o.values() {
                collect_refs(x, file, paths)
            }
        }
        _ => {}
    }
}
