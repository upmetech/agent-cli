#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    fn apply(root: &Path, old: &Tree, new: &Tree, v: &str, fail: Option<usize>) -> Result<usize> {
        super::apply(root, old, new, v, local(root)?.as_deref(), fail)
    }
    #[test]
    fn config_changed_before_apply() {
        let d = tempfile::tempdir().unwrap();
        fs::write(
            d.path().join("agent.toml"),
            config::initial("private", "0.1.0"),
        )
        .unwrap();
        assert!(super::apply(d.path(), &Tree::default(), &tree(), "0.2.0", None, None).is_err());
        assert!(!d.path().join("AGENTS.md").exists());
    }
    fn tree() -> Tree {
        Tree {
            files: BTreeMap::from([
                ("AGENTS.md".into(), b"hello".to_vec()),
                (".agents/skills/basic/SKILL.md".into(), b"standard".to_vec()),
                (".agents/rules/project.md".into(), b"mine".to_vec()),
            ]),
            ..Default::default()
        }
    }
    #[test]
    fn upgrade_removes_only_retired_empty_directories() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        let mut old = tree();
        old.files
            .insert(".agents/skills/basic/sub/file".into(), vec![1]);
        old.executable
            .insert(".agents/skills/basic/sub/file".into());
        apply(r, &Tree::default(), &old, "0.1.0", None).unwrap();
        assert_eq!(
            state(r, ".agents/skills/basic/sub/file")
                .unwrap()
                .unwrap()
                .mode,
            0o555
        );
        assert!(apply(r, &old, &tree(), "0.2.0", Some(2)).is_err());
        assert!(r.join(".agents/skills/basic/sub/file").exists());
        apply(r, &old, &tree(), "0.2.0", None).unwrap();
        assert!(!r.join(".agents/skills/basic/sub").exists());
        assert_eq!(apply(r, &tree(), &tree(), "0.2.0", None).unwrap(), 0);
    }
    #[test]
    fn sync_cycle() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        let t = tree();
        assert!(apply(r, &Tree::default(), &t, "0.1.0", None).unwrap() > 0);
        assert_eq!(apply(r, &t, &t, "0.1.0", None).unwrap(), 0);
        let user = r.join(".agents/skills/user");
        fs::create_dir(&user).unwrap();
        fs::write(user.join("broken"), "x").unwrap();
        assert!(inspect(r, &t, &[]).iter().all(|x| x.level == "info"));
        let mut newer = t.clone();
        newer.files.insert("AGENTS.md".into(), b"new".to_vec());
        assert!(apply(r, &t, &newer, "0.2.0", Some(1)).is_err());
        assert_eq!(fs::read(r.join("AGENTS.md")).unwrap(), b"hello");
        fs::write(r.join(".agents/skills/basic/extra"), "x").unwrap();
        assert!(apply(r, &t, &t, "0.1.0", None).is_err());
        assert!(inspect(r, &t, &[]).iter().any(|f| f.level == "error"));
    }
    #[test]
    fn collision() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        fs::write(r.join("AGENTS.md"), "private").unwrap();
        assert!(apply(r, &Tree::default(), &tree(), "0.1.0", None).is_err());
        assert!(!r.join("src").exists());
        fs::remove_file(r.join("AGENTS.md")).unwrap();
        symlink(d.path(), r.join(".agents")).unwrap();
        assert!(apply(r, &Tree::default(), &tree(), "0.1.0", None).is_err());
    }
}
use crate::{Finding, config};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use walkdir::WalkDir;
#[derive(Clone, Default)]
pub struct Tree {
    pub files: BTreeMap<String, Vec<u8>>,
    pub executable: BTreeSet<String>,
}
impl Tree {
    fn mode(&self, p: &str) -> u32 {
        if p == CUSTOM {
            0o644
        } else if self.executable.contains(p) {
            0o555
        } else {
            0o444
        }
    }
}
const CUSTOM: &str = ".agents/rules/project.md";
const DIRS: &[&str] = &[
    ".agents",
    ".agents/rules",
    ".agents/skills",
    "docs",
    "docs/architecture",
    "docs/development",
    "docs/superpowers",
    "docs/superpowers/specs",
    "docs/superpowers/plans",
    "kanban",
    "kanban/board",
    "kanban/board/epics",
    "kanban/board/1-backlog",
    "kanban/board/2-in-progress",
    "kanban/board/4-done",
    "kanban/board/5-canceled",
    "kanban/archive",
    "kanban/archive/epics",
    "kanban/archive/4-done",
    "kanban/archive/5-canceled",
    "src",
];
fn safe_parents(root: &Path, rel: &Path) -> Result<()> {
    let mut p = root.to_owned();
    for c in rel.parent().context("Expected relative path")?.components() {
        ensure!(matches!(c, std::path::Component::Normal(_)), "Invalid path");
        p.push(c);
        if p.symlink_metadata().is_ok() {
            ensure!(
                p.symlink_metadata()?.is_dir(),
                "Expected a real directory at {}",
                p.display()
            );
        }
    }
    Ok(())
}
#[derive(Clone, PartialEq, Eq)]
struct State {
    bytes: Vec<u8>,
    mode: u32,
}
fn state(root: &Path, p: &str) -> Result<Option<State>> {
    let path = root.join(p);
    safe_parents(root, Path::new(p))?;
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(meta) => {
            ensure!(
                meta.is_file() && meta.len() <= 16 * 1024 * 1024,
                "Expected regular file at {p}"
            );
            let mut bytes = Vec::new();
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)?
                .read_to_end(&mut bytes)?;
            Ok(Some(State {
                bytes,
                mode: meta.permissions().mode() & 0o7777,
            }))
        }
    }
}
pub fn reference_text(root: &Path, path: &str) -> Result<String> {
    let s = state(root, path)?.with_context(|| format!("Missing {path}"))?;
    ensure!(s.mode & 0o111 == 0, "Executable reference document: {path}");
    let text = String::from_utf8(s.bytes).with_context(|| format!("Invalid UTF-8 at {path}"))?;
    ensure!(!text.trim().is_empty(), "Empty document: {path}");
    Ok(text)
}
pub fn local(root: &Path) -> Result<Option<String>> {
    state(root, "agent.toml")?
        .map(|s| String::from_utf8(s.bytes).map_err(Into::into))
        .transpose()
}
fn standard(tree: &Tree) -> BTreeSet<&str> {
    tree.files
        .keys()
        .filter_map(|s| s.strip_prefix(".agents/skills/")?.split('/').next())
        .collect()
}
fn unexpected_skills(root: &Path, tree: &Tree) -> Result<Vec<String>> {
    let mut extra = vec![];
    for name in standard(tree) {
        let rel = format!(".agents/skills/{name}");
        safe_parents(root, Path::new(&rel))?;
        let dir = root.join(rel);
        if !dir.try_exists()? {
            continue;
        }
        ensure!(dir.symlink_metadata()?.is_dir(), "Unsafe skill path");
        for item in WalkDir::new(dir).follow_links(false).min_depth(1) {
            let item = item?;
            let p = item
                .path()
                .strip_prefix(root)?
                .to_str()
                .context("Non-UTF8 protected path")?;
            if item.file_type().is_dir()
                && tree.files.keys().any(|k| k.starts_with(&format!("{p}/")))
            {
                continue;
            }
            if !tree.files.contains_key(p) {
                extra.push(p.to_string());
            }
        }
    }
    Ok(extra)
}
pub fn inspect(root: &Path, tree: &Tree, allowed: &[String]) -> Vec<Finding> {
    let mut out = vec![];
    for d in DIRS {
        if safe_parents(root, Path::new(d)).is_err()
            || !root.join(d).symlink_metadata().is_ok_and(|m| m.is_dir())
        {
            out.push(Finding::new(
                "WS001",
                "error",
                d,
                "Missing or unsafe directory",
                "Inspect the path before running sync",
            ));
        }
    }
    for (p, b) in &tree.files {
        let s = state(root, p);
        if !matches!(s,Ok(Some(ref f)) if p==CUSTOM || f.bytes==*b&&f.mode==tree.mode(p)) {
            out.push(Finding::new(
                if p.contains("/skills/") {
                    "SK001"
                } else {
                    "WS002"
                },
                "error",
                p,
                "Missing, unreadable or modified file or permissions",
                "Review local changes and run sync",
            ));
        }
    }
    let std = standard(tree);
    match unexpected_skills(root, tree) {
        Ok(extra) => {
            for p in extra {
                out.push(Finding::new(
                    "SK004",
                    "error",
                    p,
                    "Unexpected protected file",
                    "Move project extensions to a separate skill",
                ));
            }
        }
        Err(_) => out.push(Finding::new(
            "SK003",
            "error",
            ".agents/skills",
            "Cannot inspect protected tree",
            "Check links and permissions",
        )),
    }
    let skills = root.join(".agents/skills");
    if safe_parents(root, Path::new(".agents/skills")).is_ok()
        && skills.symlink_metadata().is_ok_and(|m| m.is_dir())
    {
        for e in fs::read_dir(skills).into_iter().flatten().flatten() {
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_string();
            let label = if std.contains(name.as_str()) {
                "Standard skill"
            } else {
                "Project skill (inventory only)"
            };
            out.push(Finding::new(
                "SK005",
                "info",
                format!(".agents/skills/{name}"),
                label,
                "",
            ));
        }
    }
    for dir in [
        "",
        "docs",
        "docs/superpowers",
        ".agents",
        "kanban",
        "kanban/board",
        "kanban/archive",
        "docs/architecture",
        "docs/development",
        "docs/superpowers/specs",
        "docs/superpowers/plans",
        "kanban/board/1-backlog",
        "kanban/board/2-in-progress",
        "kanban/board/4-done",
        "kanban/board/5-canceled",
        "kanban/board/epics",
        "kanban/archive/epics",
        "kanban/archive/4-done",
        "kanban/archive/5-canceled",
    ] {
        if !dir.is_empty()
            && (safe_parents(root, Path::new(dir)).is_err()
                || !root.join(dir).symlink_metadata().is_ok_and(|m| m.is_dir()))
        {
            continue;
        }
        let pattern = dir.starts_with("docs/") && dir != "docs/superpowers"
            || dir.starts_with("kanban/") && dir.matches('/').count() > 1;
        for e in fs::read_dir(root.join(dir)).into_iter().flatten().flatten() {
            let path = Path::new(dir).join(e.file_name());
            let p = path.to_string_lossy();
            if DIRS.contains(&p.as_ref())
                || tree.files.contains_key(p.as_ref())
                || matches!(
                    p.as_ref(),
                    "agent.toml"
                        | "tmp"
                        | ".git"
                        | ".gitignore"
                        | ".DS_Store"
                        | ".claude"
                        | ".codex"
                        | ".kimi"
                )
                || allowed.contains(&p.to_string())
                || pattern && p.ends_with(".md") && e.file_type().is_ok_and(|t| t.is_file())
            {
                continue;
            }
            out.push(Finding::new(
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    "WS012"
                } else {
                    "WS011"
                },
                "warning",
                path,
                "Unknown entry",
                "Check the workspace layout",
            ));
        }
    }
    out
}
struct Change {
    path: String,
    before: Option<State>,
    after: Option<State>,
}
fn install(path: &Path, state: Option<&State>) -> Result<()> {
    if let Some(s) = state {
        let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        file.write_all(&s.bytes)?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(s.mode))?;
        file.as_file().sync_all()?;
        file.persist(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}
pub fn apply(
    root: &Path,
    old: &Tree,
    new: &Tree,
    version: &str,
    expected: Option<&str>,
    fail_after: Option<usize>,
) -> Result<usize> {
    let mut conflicts = vec![];
    let mut changes = vec![];
    let mut dirs: BTreeSet<PathBuf> = DIRS.iter().map(PathBuf::from).collect();
    let mut retired = BTreeSet::new();
    let mut all = old.clone();
    all.files.extend(new.files.clone());
    for p in all.files.keys() {
        let mut parent = Path::new(p).parent();
        while let Some(d) = parent.filter(|d| !d.as_os_str().is_empty()) {
            if new.files.contains_key(p) {
                dirs.insert(d.to_owned());
            } else {
                retired.insert(d.to_owned());
            }
            parent = d.parent();
        }
        let current = match state(root, p) {
            Ok(x) => x,
            Err(_) => {
                conflicts.push(p.clone());
                continue;
            }
        };
        if p == CUSTOM && current.is_some() {
            continue;
        }
        if let Some(s) = &current
            && ((!old.files.contains_key(p) && new.files.get(p) != Some(&s.bytes))
                || (!new.files.contains_key(p) && old.files.get(p) != Some(&s.bytes)))
        {
            conflicts.push(p.clone());
            continue;
        }
        let after = new.files.get(p).map(|b| State {
            bytes: b.clone(),
            mode: new.mode(p),
        });
        if current != after {
            changes.push(Change {
                path: p.clone(),
                before: current,
                after,
            });
        }
    }
    retired.retain(|d| !dirs.contains(d));
    for d in dirs.union(&retired) {
        if safe_parents(root, d).is_err()
            || root.join(d).symlink_metadata().is_ok_and(|m| !m.is_dir())
        {
            conflicts.push(d.display().to_string());
        }
    }
    if conflicts.is_empty() {
        conflicts.extend(unexpected_skills(root, &all)?);
    }
    ensure!(
        conflicts.is_empty(),
        "Move conflicting project files before sync: {}",
        conflicts.join(", ")
    );
    let before = state(root, "agent.toml")?;
    ensure!(
        before.as_ref().map(|s| s.bytes.as_slice()) == expected.map(str::as_bytes),
        "agent.toml changed during sync"
    );
    let text = if let Some(s) = &before {
        let input = std::str::from_utf8(&s.bytes)?;
        config::parse(input)?;
        let mut doc = input.parse::<toml_edit::DocumentMut>()?;
        if doc["workspace"]["version"].as_str() == Some(version) {
            input.into()
        } else {
            doc["workspace"]["version"] = toml_edit::value(version);
            doc.to_string()
        }
    } else {
        config::initial(
            root.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("workspace"),
            version,
        )
    };
    let after = Some(State {
        bytes: text.into_bytes(),
        mode: before.as_ref().map_or(0o644, |s| s.mode),
    });
    if before != after {
        changes.push(Change {
            path: "agent.toml".into(),
            before,
            after,
        });
    }
    let mut created = vec![];
    let mut removed = vec![];
    let mut done = 0usize;
    let result = (|| -> Result<()> {
        for d in dirs {
            let path = root.join(&d);
            safe_parents(root, &d)?;
            if !path.try_exists()? {
                fs::create_dir(&path)?;
                created.push(path);
            }
            ensure!(
                root.join(d).symlink_metadata()?.is_dir(),
                "Directory changed during sync"
            );
        }
        let mut pending = retired.iter().rev();
        for change in changes.iter().map(Some).chain([None]) {
            if change.is_none_or(|c| c.path == "agent.toml") {
                for d in pending.by_ref() {
                    safe_parents(root, d)?;
                    let path = root.join(d);
                    match fs::symlink_metadata(&path) {
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                        m => {
                            let m = m?;
                            ensure!(m.is_dir(), "Unexpected retired path");
                            fs::remove_dir(&path)?;
                            removed.push((d, m.permissions()));
                        }
                    }
                }
                validate(root, new)?;
            }
            let Some(c) = change else { break };
            ensure!(
                state(root, &c.path)? == c.before,
                "Concurrent edit to {}",
                c.path
            );
            install(&root.join(&c.path), c.after.as_ref())?;
            done += 1;
            if fail_after == Some(done) {
                bail!("Injected write failure")
            }
        }
        validate(root, new)
    })();
    if let Err(e) = result {
        let mut failed = vec![];
        for (d, mode) in removed.iter().rev() {
            let path = root.join(d);
            if safe_parents(root, d).is_err()
                || fs::create_dir(&path)
                    .and_then(|_| fs::set_permissions(&path, mode.clone()))
                    .is_err()
            {
                failed.push(d.display().to_string());
            }
        }
        for c in changes[..done].iter().rev() {
            if !state(root, &c.path).is_ok_and(|s| s == c.after)
                || install(&root.join(&c.path), c.before.as_ref()).is_err()
            {
                failed.push(c.path.clone());
            }
        }
        for d in created.iter().rev() {
            let _ = fs::remove_dir(d);
        }
        if !failed.is_empty() {
            return Err(e.context(format!("Rollback incomplete: {}", failed.join(", "))));
        }
        return Err(e);
    }
    Ok(done + created.len() + removed.len())
}
fn validate(root: &Path, new: &Tree) -> Result<()> {
    ensure!(
        unexpected_skills(root, new)?.is_empty(),
        "Unexpected files in managed skills"
    );
    for (p, b) in &new.files {
        let s = state(root, p)?.context("Missing file after sync")?;
        ensure!(
            p == CUSTOM || (s.bytes == *b && s.mode == new.mode(p)),
            "Verification failed: {p}"
        );
    }
    Ok(())
}
