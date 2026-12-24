use super::*;
use crate::config::Repo;
pub mod config;
pub mod inventory;

pub(super) fn prepare(
    root: &Path,
    repos: &[Repo],
    cfg: &Path,
    raw: &mut String,
    profile: &mut Profile,
) -> Result<Value> {
    let Some(c) = &profile.discovery else {
        return Ok(Value::Null);
    };
    config::validate(c, repos)?;
    for a in c.applications.values() {
        if let Some(db) = &a.database {
            profile.databases.insert(a.key.clone(), db.clone());
        }
    }
    let doc: toml::Value = toml::from_str(raw)?;
    ensure!(
        doc.as_table().is_some_and(|t| t.len() == 1),
        "invalid_profile"
    );
    let manual = inputs::safe(root, &cfg.with_file_name("graph.calls.toml"))?;
    if manual.exists() {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Calls {
            calls: Vec<Manual>,
        }
        let text = fs::read_to_string(manual)?;
        profile.calls = crate::config::decode::<Calls>(&text)
            .context("invalid_profile")?
            .calls;
        raw.push_str(&hash(text));
    }
    let mut outside = Set::new();
    for entry in fs::read_dir(inputs::safe(root, Path::new("src"))?)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name != "worktrees"
            && entry.file_type()?.is_dir()
            && !repos.iter().any(|r| r.name == name)
        {
            outside.insert(name);
        }
    }
    Ok(json!({"repositories":{},"unregistered":outside}))
}
pub mod contracts;
