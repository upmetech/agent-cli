#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn update_cache_and_rollback() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("cached");
        let exe = d.path().join("agent-cli");
        let binary = b"#!/bin/sh\necho agent-cli 0.2.0\n";
        let hash = digest(binary);
        store(&file, b"broken").unwrap();
        assert!(cached_binary(&file, &hash, || Ok(vec![0])).is_err());
        cached_binary(&file, &hash, || Ok(binary.to_vec())).unwrap();
        assert_eq!(
            cached_binary(&file, &hash, || panic!("cache miss")).unwrap(),
            binary
        );
        store(&exe, b"old").unwrap();
        assert!(replace(&exe, binary, "0.3.0", |_| panic!("wrong version")).is_err());
        let err = replace(&exe, binary, "0.2.0", |p| {
            assert_eq!(fs::read(p).unwrap(), binary);
            std::io::Error::other("restart failed")
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "restart failed");
        assert_eq!(fs::read(&exe).unwrap(), b"old");
    }
    #[test]
    fn reject_damaged() {
        assert!(verify_hash(b"new", &digest(b"old")).is_err());
    }
    #[test]
    fn fixed_sources() {
        assert!(!managed(".agents/skills/../foreign"));
        assert!(managed(".agents/skills/demo/SKILL.md"));
        assert!(!managed("README.md"));
    }
}
use crate::{config, sync::Tree};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::Path,
    process::Command,
};
pub const WS: &str = "upmetech/agent-workspace";
const CLI: &str = "upmetech/agent-cli";
const API: &str = "https://api.github.com/repos";
pub const REQUIRED: [&str; 8] = [
    "AGENTS.md",
    "CLAUDE.md",
    "KIMI.md",
    ".agents/rules/workflow.md",
    ".agents/rules/kanban.md",
    ".agents/rules/project.md",
    ".agents/skills/workflow/SKILL.md",
    ".agents/skills/kanban/SKILL.md",
];
pub fn digest(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
pub fn verify_hash(b: &[u8], expected: &str) -> Result<()> {
    ensure!(digest(b) == expected, "Release checksum mismatch");
    Ok(())
}
fn managed(path: &str) -> bool {
    REQUIRED.contains(&path)
        || (path.starts_with(".agents/skills/")
            && path.split('/').count() >= 4
            && path
                .split('/')
                .all(|c| !matches!(c, "" | "." | "..") && !c.contains(['?', '#', '%', '\\'])))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    workspace: Pin,
    engine: Engine,
    template: config::Template,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    version: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Engine {
    version: String,
    sha256_darwin_arm64: String,
    sha256_linux_x86_64: String,
}
fn metadata(input: &str, stable: bool) -> Result<Metadata> {
    let pin: Metadata = config::decode(input)?;
    ensure!(
        config::version(&pin.workspace.version) && config::version(&pin.engine.version),
        "Expected stable X.Y.Z versions"
    );
    ensure!(
        pin.template.enabled == Some(false),
        "Reference must declare its template exception"
    );
    let template = config::validate_template(pin.template)?;
    for (platform, hash) in [
        ("darwin_arm64", &pin.engine.sha256_darwin_arm64),
        ("linux_x86_64", &pin.engine.sha256_linux_x86_64),
    ] {
        ensure!(
            (!stable && hash == "UNRELEASED")
                || (hash.len() == 64
                    && hash
                        .bytes()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))),
            "Expected lowercase SHA-256 for engine.sha256_{platform}"
        );
    }
    Ok(Metadata { template, ..pin })
}

pub fn check_reference(root: &Path, stable: bool) -> Result<()> {
    use crate::sync::reference_text;
    metadata(&reference_text(root, "agent.toml")?, stable)?;
    for path in REQUIRED {
        let text = reference_text(root, path)?;
        if !path.contains('/') {
            for rule in REQUIRED.iter().filter(|p| p.starts_with(".agents/rules/")) {
                ensure!(text.contains(rule), "{path} must reference {rule}");
            }
        } else if let Some(name) = path
            .strip_prefix(".agents/skills/")
            .and_then(|v| v.strip_suffix("/SKILL.md"))
        {
            let mut lines = text.lines();
            ensure!(
                lines.next() == Some("---")
                    && lines.next() == Some(format!("name: {name}").as_str())
                    && lines
                        .next()
                        .and_then(|l| l.strip_prefix("description: "))
                        .is_some_and(|s| !s.trim().is_empty())
                    && lines.any(|l| l == "---"),
                "Invalid front matter in {path}"
            );
        }
    }
    for entry in walkdir::WalkDir::new(root.join(".agents")).follow_root_links(false) {
        let entry = entry?;
        let path = entry.path().strip_prefix(root)?;
        ensure!(
            REQUIRED.iter().any(|p| Path::new(p).starts_with(path)),
            "Unexpected reference path {}",
            path.display()
        );
    }
    Ok(())
}

pub struct Release {
    pub version: String,
    pub tree: Tree,
    pub sha: String,
}
#[cfg(test)]
thread_local! {
    static RESPONSES:std::cell::RefCell<std::collections::HashMap<String,Vec<u8>>>=Default::default();
}
#[cfg(test)]
fn fetch(url: &str) -> Result<Vec<u8>> {
    RESPONSES
        .with_borrow(|data| data.get(url).cloned())
        .with_context(|| format!("Unexpected fixture URL {url}"))
}
#[cfg(test)]
pub fn fixture(version: &str, sha: &str, tree: &Tree) {
    use serde_json::json;
    let hash = digest(&fs::read(std::env::current_exe().unwrap()).unwrap());
    let engine = env!("CARGO_PKG_VERSION");
    let metadata = format!(
        r#"[workspace]
version="{version}"
[engine]
version="{engine}"
sha256_darwin_arm64="{hash}"
sha256_linux_x86_64="{hash}"
[template]
enabled=false
reason="Reference"
"#
    );
    let release = json!({"tag_name":format!("v{version}"),"draft":false,"prerelease":false});
    let raw = format!("https://raw.githubusercontent.com/{WS}/{sha}");
    RESPONSES.with_borrow_mut(|data| {
        for endpoint in ["latest".to_string(), format!("tags/v{version}")] {
            data.insert(
                format!("{API}/{WS}/releases/{endpoint}"),
                release.to_string().into_bytes(),
            );
        }
        data.insert(
            format!("{API}/{WS}/commits/refs%2Ftags%2Fv{version}"),
            json!({"sha":sha}).to_string().into_bytes(),
        );
        data.insert(format!("{raw}/agent.toml"), metadata.into_bytes());
        let mut entries = vec![];
        for (path, bytes) in &tree.files {
            entries.push(json!({"path":path,"type":"blob","mode":"100644"}));
            data.insert(format!("{raw}/{path}"), bytes.clone());
        }
        data.insert(
            format!("{API}/{WS}/git/trees/{sha}?recursive=1"),
            json!({"truncated":false,"tree":entries})
                .to_string()
                .into_bytes(),
        );
    });
}
#[cfg(not(test))]
fn fetch(url: &str) -> Result<Vec<u8>> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(std::time::Duration::from_secs(90)))
        .build()
        .into();
    let mut res = agent
        .get(url)
        .header("User-Agent", "upmetech-agent-cli")
        .call()
        .with_context(|| format!("Unable to fetch {url}"))?;
    Ok(res
        .body_mut()
        .with_config()
        .limit(128 * 1024 * 1024)
        .read_to_vec()?)
}
fn json(url: &str) -> Result<Value> {
    Ok(serde_json::from_slice(&fetch(url)?)?)
}
fn revision(v: &str) -> Result<String> {
    ensure!(config::version(v), "Invalid stable release version");
    let commit = json(&format!("{API}/{WS}/commits/refs%2Ftags%2Fv{v}"))?;
    let sha = commit["sha"].as_str().context("Missing SHA")?;
    ensure!(
        sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid commit"
    );
    Ok(sha.to_owned())
}
fn raw(sha: &str, p: &str) -> Result<Vec<u8>> {
    fetch(&format!("https://raw.githubusercontent.com/{WS}/{sha}/{p}"))
}
fn read_tree(sha: &str) -> Result<Tree> {
    let data = json(&format!("{API}/{WS}/git/trees/{sha}?recursive=1"))?;
    ensure!(data["truncated"] == false, "Incomplete reference tree");
    let mut tree = Tree::default();
    for x in data["tree"].as_array().context("Missing tree")? {
        let p = x["path"].as_str().context("Missing tree entry path")?;
        if !managed(p) || x["type"] == "tree" {
            continue;
        }
        ensure!(
            (x["mode"] == "100644" || x["mode"] == "100755" && p.starts_with(".agents/skills/"))
                && x["type"] == "blob",
            "Unexpected type in reference: {p}"
        );
        if x["mode"] == "100755" {
            tree.executable.insert(p.into());
        }
        tree.files.insert(p.into(), raw(sha, p)?);
    }
    for p in REQUIRED {
        ensure!(tree.files.contains_key(p), "Missing reference file {p}");
    }
    Ok(tree)
}
pub fn previous(v: &str) -> Result<Tree> {
    let rel = json(&format!("{API}/{WS}/releases/tags/v{v}"))?;
    ensure!(
        rel["draft"] == false && rel["prerelease"] == false,
        "Unapproved prior release"
    );
    read_tree(&revision(v)?)
}
pub fn latest() -> Result<Release> {
    let release = json(&format!("{API}/{WS}/releases/latest"))?;
    ensure!(
        release["draft"] == false && release["prerelease"] == false,
        "Expected a stable workspace release"
    );
    let v = release["tag_name"]
        .as_str()
        .and_then(|v| v.strip_prefix('v'))
        .context("Expected vX.Y.Z")?;
    let sha = revision(v)?;
    let pin = metadata(std::str::from_utf8(&raw(&sha, "agent.toml")?)?, true)?;
    ensure!(
        pin.workspace.version == v,
        "Release metadata does not match tag"
    );
    update(&pin.engine)?;
    Ok(Release {
        version: v.into(),
        tree: read_tree(&sha)?,
        sha,
    })
}
fn store(path: &Path, data: &[u8]) -> Result<()> {
    let mut f = tempfile::NamedTempFile::new_in(path.parent().context("No parent")?)?;
    f.write_all(data)?;
    f.as_file()
        .set_permissions(fs::Permissions::from_mode(0o755))?;
    f.as_file().sync_all()?;
    f.persist(path)?;
    Ok(())
}
fn update(engine: &Engine) -> Result<()> {
    let (asset, hash) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => ("agent-cli-darwin-arm64", &engine.sha256_darwin_arm64),
        ("linux", "x86_64") => ("agent-cli-linux-amd64", &engine.sha256_linux_x86_64),
        _ => bail!("Unsupported platform"),
    };
    ensure!(
        hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "Missing trusted binary digest"
    );
    let exe = std::env::current_exe()?.canonicalize()?;
    if engine.version == env!("CARGO_PKG_VERSION") && verify_hash(&fs::read(&exe)?, hash).is_ok() {
        return Ok(());
    }
    ensure!(
        std::env::var_os("AGENT_RESTARTED").is_none(),
        "Updated executable still mismatches the requested release"
    );
    let dir = exe.parent().context("No install directory")?;
    let guard = fs::File::open(dir)?;
    fs2::FileExt::try_lock_exclusive(&guard).context("Another update is running")?;
    let cache = std::path::PathBuf::from(std::env::var_os("HOME").context("Missing HOME")?)
        .join(".cache/agent-cli/binaries");
    fs::create_dir_all(&cache)?;
    let bytes = cached_binary(&cache.join(hash), hash, || {
        fetch(&format!(
            "https://github.com/{CLI}/releases/download/v{}/{asset}",
            engine.version
        ))
    })?;
    replace(&exe, &bytes, &engine.version, |path| {
        Command::new(path)
            .args(std::env::args_os().skip(1))
            .env("AGENT_RESTARTED", "1")
            .exec()
    })
}
fn cached_binary(
    file: &Path,
    hash: &str,
    download: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    if let Ok(b) = fs::read(file)
        && verify_hash(&b, hash).is_ok()
    {
        return Ok(b);
    }
    let b = download()?;
    verify_hash(&b, hash)?;
    store(file, &b)?;
    Ok(b)
}
fn replace(
    exe: &Path,
    bytes: &[u8],
    version: &str,
    restart: impl FnOnce(&Path) -> std::io::Error,
) -> Result<()> {
    let dir = exe.parent().context("No install directory")?;
    let staging = tempfile::tempdir_in(dir)?;
    let candidate = staging.path().join("candidate");
    store(&candidate, bytes)?;
    let info = Command::new(&candidate).arg("--version").output()?;
    ensure!(
        info.status.success()
            && String::from_utf8_lossy(&info.stdout).trim() == format!("agent-cli {}", version),
        "Candidate version mismatch"
    );
    let old = fs::read(exe)?;
    fs::rename(candidate, exe)?;
    drop(staging);
    let err = restart(exe);
    store(exe, &old)?;
    Err(err.into())
}
