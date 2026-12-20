#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict() {
        let s = initial("demo", "0.1.0") + "\n[git]\nstale_branch_days=5\n";
        let c = parse(&s).unwrap();
        assert_eq!(c.git.stale_worktree_days, 14);
        assert!(parse(&(s + "typo=4")).is_err());
        assert!(profile("[template]\nenabled=false\nreason=' '").is_err());
        assert!(
            parse(
                &(initial("d", "1.0.0")
                    + "[[repositories]]\nname='../outside'\nurl='https://github.com/x/y'")
            )
            .is_err()
        );
    }
}
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::HashSet;
use toml_edit::{DocumentMut, value};
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    pub version: String,
    #[serde(default)]
    pub additional_directories: Vec<String>,
    #[serde(default)]
    pub additional_files: Vec<String>,
}
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub name: String,
    pub language: String,
}
#[derive(Deserialize, Default, Debug)]
#[serde(deny_unknown_fields)]
pub struct Execution {
    pub jobs: Option<usize>,
    pub heavy_jobs: Option<usize>,
}
fn fortnight() -> u64 {
    14
}
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Git {
    #[serde(default = "fortnight")]
    pub stale_branch_days: u64,
    #[serde(default = "fortnight")]
    pub stale_worktree_days: u64,
}
impl Default for Git {
    fn default() -> Self {
        Self {
            stale_branch_days: 14,
            stale_worktree_days: 14,
        }
    }
}
#[derive(Deserialize, Debug, Clone, PartialEq, Eq, Ord, PartialOrd)]
#[serde(deny_unknown_fields)]
pub struct Repo {
    pub name: String,
    pub url: String,
}
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub workspace: Workspace,
    pub project: Project,
    #[serde(default)]
    pub execution: Execution,
    #[serde(default)]
    pub git: Git,
    #[serde(default)]
    pub repositories: Vec<Repo>,
}
pub fn version(v: &str) -> bool {
    v.split('.').count() == 3
        && v.split('.')
            .all(|n| n.parse::<u32>().is_ok_and(|i| i.to_string() == n))
}
pub fn name_ok(n: &str) -> bool {
    n.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && !n.eq_ignore_ascii_case("worktrees")
}
pub fn slug(url: &str) -> Result<&str> {
    let slug = url
        .strip_prefix("https://github.com/")
        .context("Expected https://github.com/owner/repository")?;
    ensure!(
        slug.split('/').count() == 2 && slug.split('/').all(name_ok) && !slug.ends_with(".git"),
        "Invalid GitHub repository URL"
    );
    Ok(slug)
}
pub fn parse(input: &str) -> Result<Config> {
    let mut c: Config = decode(input)?;
    ensure!(version(&c.workspace.version), "Invalid workspace.version");
    ensure!(
        !c.project.name.trim().is_empty() && matches!(c.project.language.as_str(), "en" | "ru"),
        "Expected project.name and project.language (en/ru)"
    );
    ensure!(
        c.execution.jobs != Some(0)
            && c.execution.heavy_jobs != Some(0)
            && c.git.stale_branch_days > 0
            && c.git.stale_worktree_days > 0,
        "Limits must be positive"
    );
    let mut names = HashSet::new();
    let mut urls = HashSet::new();
    for r in &c.repositories {
        slug(&r.url)?;
        ensure!(
            name_ok(&r.name)
                && names.insert(r.name.to_lowercase())
                && urls.insert(r.url.to_lowercase()),
            "Duplicate or invalid repository"
        );
    }
    for path in c
        .workspace
        .additional_files
        .iter()
        .chain(&c.workspace.additional_directories)
    {
        ensure!(
            !path.is_empty() && !matches!(path.as_str(), "." | "..") && !path.contains('/'),
            "Expected a single root entry"
        );
    }
    c.repositories.sort();
    Ok(c)
}
pub fn decode<T: serde::de::DeserializeOwned>(input: &str) -> Result<T> {
    // Do not include source lines or configuration values in the report.
    let d = toml::de::Deserializer::new(input);
    serde_path_to_error::deserialize(d).map_err(|e| {
        let msg = e.inner().message();
        let mut path = e.path().to_string();
        if let Some(key) = msg
            .strip_prefix("unknown field `")
            .and_then(|v| v.split('`').next())
        {
            if path == "." {
                path.clear()
            } else if !path.ends_with(key) {
                path.push('.')
            }
            if !path.ends_with(key) {
                path.push_str(key)
            }
            anyhow::anyhow!("CFG004 unknown field {path}")
        } else {
            anyhow::anyhow!(
                "Invalid TOML or missing required field at {path} (offset {:?})",
                e.inner().span()
            )
        }
    })
}
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Template {
    pub enabled: Option<bool>,
    pub repository: Option<String>,
    pub version: Option<String>,
    pub reason: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    template: Template,
}
pub fn profile(input: &str) -> Result<Template> {
    validate_template(decode::<Profile>(input)?.template)
}
pub fn validate_template(t: Template) -> Result<Template> {
    if t.enabled == Some(false) {
        ensure!(
            t.reason.as_ref().is_some_and(|s| !s.trim().is_empty())
                && t.repository.is_none()
                && t.version.is_none(),
            "Template exception requires a reason only"
        );
    } else {
        ensure!(
            t.version.as_deref().is_some_and(version)
                && t.repository.is_some()
                && t.reason.is_none(),
            "Expected template.repository and template.version"
        );
    }
    Ok(t)
}
pub fn initial(name: &str, v: &str) -> String {
    let mut d = DocumentMut::new();
    d["workspace"]["version"] = value(v);
    d["project"]["name"] = value(name);
    d["project"]["language"] = value("en");
    d.to_string()
}
