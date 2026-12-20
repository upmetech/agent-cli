use crate::{
    Finding,
    config::{self, Config, Repo},
    git,
    github::Cache,
    release::Release,
    sync, verify,
};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::Path,
    process::Command,
    sync::{Condvar, Mutex},
};
const REGISTRY: &str = "upmetech/upme-project";
const TEMPLATE: &str = "upmetech/upme-service-template";

fn schedule<T: Send, R: Send>(
    tasks: Vec<T>,
    jobs: usize,
    heavy_jobs: usize,
    is_heavy: impl Fn(&T) -> bool + Sync,
    run: impl Fn(T) -> R + Sync,
) -> Vec<R> {
    let threads = jobs.min(tasks.len());
    let queue = Mutex::new((tasks, 0usize));
    let ready = Condvar::new();
    std::thread::scope(|s| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(|| {
                    let mut results = vec![];
                    loop {
                        let mut q = queue.lock().unwrap();
                        while !q.0.is_empty() && q.1 >= heavy_jobs && q.0.iter().all(&is_heavy) {
                            q = ready.wait(q).unwrap();
                        }
                        if q.0.is_empty() {
                            break;
                        }
                        let i =
                            q.0.iter()
                                .position(|t| !is_heavy(t) || q.1 < heavy_jobs)
                                .unwrap();
                        let task = q.0.remove(i);
                        let heavy = is_heavy(&task);
                        if heavy {
                            q.1 += 1;
                        }
                        drop(q);
                        results.push(run(task));
                        if heavy {
                            queue.lock().unwrap().1 -= 1;
                            ready.notify_all();
                        }
                    }
                    results
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect()
    })
}
fn matches_registry(expected: &[Repo], source: &str) -> Result<()> {
    #[derive(serde::Deserialize)]
    struct Inventory {
        repositories: Vec<Repo>,
    }
    let mut registry: Inventory = config::decode(source)?;
    registry.repositories.sort();
    ensure!(
        registry.repositories == expected,
        "Local inventory differs from approved registry"
    );
    Ok(())
}
fn origin(path: &Path, slug: &str) -> Result<()> {
    ensure!(
        path.symlink_metadata()?.is_dir() && path.join(".git").symlink_metadata()?.is_dir(),
        "Expected a canonical Git clone"
    );
    let out = Command::new("git")
        .current_dir(path)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .args(["remote", "get-url", "origin"])
        .output()?;
    let url = std::str::from_utf8(&out.stdout)?
        .trim()
        .trim_end_matches(".git");
    ensure!(
        out.status.success()
            && [
                format!("https://github.com/{slug}"),
                format!("git@github.com:{slug}"),
                format!("ssh://git@github.com/{slug}")
            ]
            .contains(&url.to_string()),
        "Untrusted origin"
    );
    Ok(())
}
fn authorize(api: &Cache, slug: &str, path: &Path) -> Result<(Vec<u8>, Option<String>)> {
    let local = sync::local(path)?.context("Missing repository agent.toml")?;
    let profile = if slug == REGISTRY {
        let mut table = local
            .parse::<toml::Table>()
            .map_err(|_| anyhow::anyhow!("Invalid reference TOML"))?;
        let t = table
            .remove("template")
            .context("Missing template declaration")?;
        config::profile(&format!("template = {t}"))?
    } else {
        config::profile(&local)?
    };
    let sha = api.head(slug, "HEAD")?;
    let trusted = api.file(slug, &sha, "agent.toml")?;
    ensure!(
        local.as_bytes() == trusted,
        "Repository profile differs from approved default branch"
    );
    if profile.enabled == Some(false) {
        return Ok((api.file(slug, &sha, "Makefile")?, profile.reason));
    }
    ensure!(
        profile.repository.as_deref() == Some(TEMPLATE),
        "Template address is not trusted"
    );
    let latest = api.get(&format!("repos/{TEMPLATE}/releases/latest"))?;
    let tag = latest["tag_name"]
        .as_str()
        .context("Missing template tag")?;
    let v = profile.version.context("Missing template.version")?;
    ensure!(
        latest["draft"] == false && latest["prerelease"] == false && tag == format!("v{v}"),
        "Declared template v{v}, required {tag}"
    );
    let sha = api.head(TEMPLATE, &format!("refs%2Ftags%2F{tag}"))?;
    Ok((api.file(TEMPLATE, &sha, "Makefile")?, None))
}

enum Job {
    Audit(Repo),
    Make(Repo, Vec<u8>, bool),
}
fn path_error(path: &Path, e: anyhow::Error) -> Finding {
    if e.to_string().starts_with("CFG004") {
        return Finding::new(
            "CFG004",
            "error",
            path.join("agent.toml"),
            e.to_string(),
            "Correct the unknown repository parameter.",
        );
    }
    Finding::new(
        "REPO001",
        "error",
        path,
        format!("NOT RUN: {e}"),
        "Verify the registry, clone, default branch and approved template.",
    )
}
pub fn run(
    root: &Path,
    c: &Config,
    rel: &Release,
    opts: &crate::Options,
    out: &Path,
) -> Result<Vec<Finding>> {
    run_with_cache(root, c, rel, opts, out, Cache::default())
}
fn run_with_cache(
    root: &Path,
    c: &Config,
    rel: &Release,
    opts: &crate::Options,
    out: &Path,
    api: Cache,
) -> Result<Vec<Finding>> {
    let mut findings = sync::inspect(
        root,
        &rel.tree,
        &[
            c.workspace.additional_directories.clone(),
            c.workspace.additional_files.clone(),
        ]
        .concat(),
    );
    if c.workspace.version != rel.version {
        findings.push(Finding::new(
            "WS013",
            "error",
            "agent.toml",
            format!(
                "Installed {}, required {}",
                c.workspace.version, rel.version
            ),
            "Run agent-cli sync",
        ));
        return Ok(findings);
    }
    if let Some(name) = &opts.repo {
        ensure!(
            c.repositories.iter().any(|r| &r.name == name),
            "Unknown repository"
        );
    }
    if c.repositories.is_empty() {
        let src = root.join("src");
        if src.symlink_metadata().is_ok_and(|m| m.is_dir())
            && std::fs::read_dir(src)?.next().is_some()
        {
            findings.push(path_error(
                Path::new("agent.toml"),
                anyhow::anyhow!("Empty repository list with existing sources"),
            ));
        }
        return Ok(findings);
    }
    let registry = (|| -> Result<()> {
        let rev = api.head(REGISTRY, "HEAD")?;
        let data = api.file(REGISTRY, &rev, "agent.toml")?;
        matches_registry(&c.repositories, std::str::from_utf8(&data)?)
    })();
    let cpus = std::thread::available_parallelism().map_or(2, usize::from);
    let jobs = opts.jobs.or(c.execution.jobs).unwrap_or(cpus.min(8));
    let heavy = opts
        .heavy_jobs
        .or(c.execution.heavy_jobs)
        .unwrap_or((cpus / 4).clamp(1, 2));
    ensure!(jobs > 0 && heavy > 0, "Limits must be positive");
    let mut tasks = vec![];
    for repo in c
        .repositories
        .iter()
        .filter(|r| opts.repo.as_ref().is_none_or(|n| &r.name == n))
    {
        let dir = root.join("src").join(&repo.name);
        let checked = (|| -> Result<_> {
            ensure!(
                root.join("src").symlink_metadata()?.is_dir(),
                "Unsafe src directory"
            );
            let slug = config::slug(&repo.url)?;
            origin(&dir, slug)?;
            if let Err(e) = &registry {
                findings.extend(git::audit(
                    &dir,
                    slug,
                    c.git.stale_branch_days,
                    c.git.stale_worktree_days,
                    &|_| anyhow::bail!("Registry unavailable"),
                ));
                anyhow::bail!("{e}")
            }
            tasks.push(Job::Audit(repo.clone()));
            if slug == crate::release::WS {
                let (level, message, action) = match crate::release::check_reference(&dir, false) {
                    Ok(()) => ("info", "Reference validation passed".to_owned(), ""),
                    Err(e) => (
                        "error",
                        format!("Invalid reference: {e:#}"),
                        "Run agent-cli check-reference in the reference repository.",
                    ),
                };
                findings.push(Finding::new("REF001", level, &dir, message, action));
                return Ok(());
            }
            let (file, exemption) = authorize(&api, slug, &dir)?;
            let templated = exemption.is_none();
            if let Some(reason) = exemption {
                findings.push(Finding::new(
                    "REPO002",
                    "info",
                    &dir,
                    format!("Template verification exempt by approved profile: {reason}"),
                    "See template.reason",
                ));
            }
            tasks.push(Job::Make(repo.clone(), file, templated));
            Ok(())
        })();
        if let Err(e) = checked {
            findings.push(path_error(&dir, e));
        }
    }
    let results = schedule(
        tasks,
        jobs,
        heavy,
        |job| opts.full && matches!(job, Job::Make(..)),
        |job| match job {
            Job::Audit(r) => git::audit(
                &root.join("src").join(&r.name),
                config::slug(&r.url).unwrap(),
                c.git.stale_branch_days,
                c.git.stale_worktree_days,
                &|key| api.get(key),
            ),
            Job::Make(r, bytes, templated) => {
                let dest = out.join(&r.name);
                if let Err(e) = fs::create_dir(&dest) {
                    return vec![path_error(&dest, e.into())];
                }
                verify::run(
                    &root.join("src").join(r.name),
                    &bytes,
                    templated,
                    opts.full,
                    &dest,
                )
            }
        },
    );
    findings.extend(results.into_iter().flatten());
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registered_reference_does_not_require_make() {
        use crate::release::WS;
        use base64::Engine;
        use serde_json::json;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let dir = root.join("src/reference");
        fs::create_dir_all(&dir).unwrap();
        for args in [
            vec!["init", "-q"],
            vec![
                "remote",
                "add",
                "origin",
                "https://github.com/upmetech/agent-workspace.git",
            ],
        ] {
            assert!(
                Command::new("git")
                    .current_dir(&dir)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let inventory =
            format!("[[repositories]]\nname='reference'\nurl='https://github.com/{WS}'");
        let cfg = config::parse(&(config::initial("fixture", "0.1.0") + &inventory)).unwrap();
        let sha = "a".repeat(40);
        let rel = Release {
            version: "0.1.0".into(),
            sha: sha.clone(),
            tree: sync::Tree::default(),
        };
        let content = base64::engine::general_purpose::STANDARD.encode(inventory);
        for full in [false, true] {
            let api = Cache::default();
            for (key, value) in [
                (format!("repos/{REGISTRY}/commits/HEAD"), json!({"sha":sha})),
                (
                    format!("repos/{REGISTRY}/contents/agent.toml?ref={sha}"),
                    json!({"type":"file","encoding":"base64","content":content}),
                ),
                (format!("repos/{WS}"), json!({"default_branch":"main"})),
                (format!("repos/{WS}/branches?per_page=100"), json!([])),
                (
                    format!("repos/{WS}/pulls?state=all&per_page=100"),
                    json!([]),
                ),
            ] {
                api.cached(&key, || Ok(value)).unwrap();
            }
            let opts = crate::Options {
                full,
                ..Default::default()
            };
            let results = run_with_cache(root, &cfg, &rel, &opts, root, api).unwrap();
            assert!(results.iter().any(|f| f.code == "REF001"
                && f.level == "error"
                && f.message.contains("agent.toml")));
            assert!(results.iter().any(|f| f.code.starts_with("GIT")));
            assert!(
                !results
                    .iter()
                    .any(|f| f.code.starts_with("MAKE") || f.code == "REPO001")
            );
        }
    }
    #[test]
    fn profile_uses_remote_approval() {
        use base64::Engine;
        use serde_json::json;
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("agent.toml");
        let api = Cache::default();
        let sha = "a".repeat(40);
        let approved = "[workspace]\nversion='0.1.0'\n[template]\nenabled=false\nreason='registry'";
        api.cached(&format!("repos/{REGISTRY}/commits/HEAD"), || {
            Ok(json!({"sha":sha}))
        })
        .unwrap();
        for (path, text) in [("agent.toml", approved), ("Makefile", "verify:")] {
            api.cached(&format!("repos/{REGISTRY}/contents/{path}?ref={sha}"),||Ok(json!({"type":"file","encoding":"base64","content":base64::engine::general_purpose::STANDARD.encode(text)}))).unwrap();
        }
        fs::write(&file, approved).unwrap();
        assert_eq!(
            authorize(&api, REGISTRY, d.path()).unwrap(),
            (b"verify:".to_vec(), Some("registry".into()))
        );
        fs::write(&file, approved.replace("registry", "forged")).unwrap();
        assert!(authorize(&api, REGISTRY, d.path()).is_err());
        fs::write(&file, "[template]\nversoin='0.1.0'").unwrap();
        let finding = path_error(
            d.path(),
            authorize(&api, "example/app", d.path()).unwrap_err(),
        );
        assert_eq!(finding.code, "CFG004");
        assert!(finding.message.contains("template.versoin"));
        assert!(finding.path.ends_with("/agent.toml"));
    }
    #[test]
    fn template_release_must_match_exactly() {
        use base64::Engine;
        use serde_json::json;
        let d = tempfile::tempdir().unwrap();
        let profile = format!("[template]\nrepository='{TEMPLATE}'\nversion='1.2.0'");
        fs::write(d.path().join("agent.toml"), &profile).unwrap();
        for v in ["1.2.0", "1.2.1", "1.3.0", "2.0.0"] {
            let api = Cache::default();
            let sha = "a".repeat(40);
            for (slug, rev, path, bytes) in [
                ("example/app", "HEAD", "agent.toml", profile.as_str()),
                (TEMPLATE, "refs%2Ftags%2Fv1.2.0", "Makefile", "verify:"),
            ] {
                api.cached(&format!("repos/{slug}/commits/{rev}"), || {
                    Ok(json!({"sha":sha}))
                })
                .unwrap();
                let content = base64::engine::general_purpose::STANDARD.encode(bytes);
                api.cached(&format!("repos/{slug}/contents/{path}?ref={sha}"), || {
                    Ok(json!({"type":"file","encoding":"base64","content":content}))
                })
                .unwrap();
            }
            api.cached(&format!("repos/{TEMPLATE}/releases/latest"), || {
                Ok(json!({"tag_name":format!("v{v}"),"draft":false,"prerelease":false}))
            })
            .unwrap();
            let result = authorize(&api, "example/app", d.path());
            if v == "1.2.0" {
                assert_eq!(result.unwrap(), (b"verify:".to_vec(), None));
            } else {
                let err = result.unwrap_err().to_string();
                assert!(err.contains("1.2.0") && err.contains(v));
            }
        }
    }
    #[test]
    fn rejects_changed_origin() {
        let d = tempfile::tempdir().unwrap();
        for args in [
            vec!["init", "-q"],
            vec![
                "remote",
                "add",
                "origin",
                "https://github.com/example/app.git",
            ],
        ] {
            assert!(
                Command::new("git")
                    .current_dir(d.path())
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        assert!(origin(d.path(), "example/app").is_ok());
        assert!(origin(d.path(), "example/another").is_err());
    }
    #[test]
    fn scheduling() {
        let tasks = vec![true, true, true, false, false];
        let n = std::sync::atomic::AtomicUsize::new(0);
        let high = std::sync::atomic::AtomicUsize::new(0);
        let heavy = std::sync::atomic::AtomicUsize::new(0);
        let result = schedule(
            tasks,
            4,
            2,
            |x| *x,
            |x| {
                use std::sync::atomic::Ordering::SeqCst;
                high.fetch_max(1 + n.fetch_add(1, SeqCst), SeqCst);
                if x {
                    assert!(heavy.fetch_add(1, SeqCst) < 2);
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
                if x {
                    heavy.fetch_sub(1, SeqCst);
                }
                n.fetch_sub(1, SeqCst);
                x
            },
        );
        assert_eq!(high.into_inner(), 4);
        assert_eq!(result.len(), 5);
    }
    #[test]
    fn trusted() {
        let input = "[[repositories]]\nname='app'\nurl='https://github.com/x/y'\n";
        let v = vec![Repo {
            name: "app".into(),
            url: "https://github.com/x/y".into(),
        }];
        assert!(matches_registry(&v, input).is_ok());
        assert!(matches_registry(&v, &input.replace("x/y", "x/other")).is_err());
    }
}
