#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn request_once_per_run() {
        let n = std::sync::atomic::AtomicUsize::new(0);
        for _ in 0..2 {
            let cache = Cache::default();
            std::thread::scope(|s| {
                for _ in 0..5 {
                    s.spawn(|| {
                        cache
                            .cached("test", || {
                                n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                Ok(Value::Null)
                            })
                            .unwrap()
                    });
                }
            });
        }
        assert_eq!(n.into_inner(), 2);
    }
    #[test]
    fn incomplete() {
        assert!(flatten(serde_json::json!([[1], null])).is_err());
    }
}
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    process::Command,
    sync::{Arc, Mutex, OnceLock},
};
type Shared = Arc<OnceLock<Result<Value, String>>>;
#[derive(Default)]
pub struct Cache(Mutex<HashMap<String, Shared>>);
fn gh(args: &[&str]) -> Result<Value> {
    let out = Command::new("gh")
        .args(["api", "--hostname", "github.com"])
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .output()
        .context("GitHub CLI unavailable")?;
    ensure!(
        out.status.success(),
        "GitHub read failed; check gh auth status and repository access"
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}
fn flatten(pages: Value) -> Result<Value> {
    let mut out = vec![];
    for page in pages
        .as_array()
        .filter(|v| !v.is_empty())
        .context("No pages")?
    {
        out.extend(
            page.as_array()
                .context("Incomplete response")?
                .iter()
                .cloned(),
        );
    }
    Ok(Value::Array(out))
}
fn branches(slug: &str) -> Result<Value> {
    let (owner, name) = slug.split_once('/').context("Invalid repository")?;
    let pages = gh(&[
        "graphql",
        "--paginate",
        "--slurp",
        "-f",
        &format!("owner={owner}"),
        "-f",
        &format!("name={name}"),
        "-f",
        "query=query($owner:String!,$name:String!,$endCursor:String){repository(owner:$owner,name:$name){refs(refPrefix:\"refs/heads/\",first:100,after:$endCursor){nodes{name target{oid}} pageInfo{hasNextPage endCursor}}}}",
    ])?;
    let mut list = vec![];
    let mut more = true;
    for page in pages.as_array().context("No branch pages")? {
        ensure!(page.get("errors").is_none(), "Partial branch response");
        let refs = &page["data"]["repository"]["refs"];
        more = refs["pageInfo"]["hasNextPage"]
            .as_bool()
            .context("Incomplete branch response")?;
        for node in refs["nodes"].as_array().context("Missing branches")? {
            list.push(json!({"name":node["name"],"commit":{"sha":node["target"]["oid"]}}));
        }
    }
    ensure!(!more, "Missing branch page");
    Ok(Value::Array(list))
}
impl Cache {
    pub fn cached(&self, key: &str, f: impl FnOnce() -> Result<Value>) -> Result<Value> {
        let cell = self
            .0
            .lock()
            .unwrap()
            .entry(key.to_owned())
            .or_default()
            .clone();
        cell.get_or_init(|| f().map_err(|e| e.to_string()))
            .clone()
            .map_err(anyhow::Error::msg)
    }
    pub fn get(&self, key: &str) -> Result<Value> {
        self.cached(key, || {
            if let Some(slug) = key
                .strip_prefix("repos/")
                .and_then(|v| v.strip_suffix("/branches?per_page=100"))
            {
                branches(slug)
            } else if key.contains("per_page=") {
                flatten(gh(&[key, "--paginate", "--slurp"])?)
            } else {
                gh(&[key])
            }
        })
    }
    pub fn file(&self, slug: &str, rev: &str, path: &str) -> Result<Vec<u8>> {
        let key = format!("repos/{slug}/contents/{path}?ref={rev}");
        let v = self.get(&key)?;
        ensure!(
            v["type"] == "file" && v["encoding"] == "base64" && v.get("target").is_none(),
            "Expected a regular GitHub file"
        );
        use base64::Engine;
        Ok(base64::engine::general_purpose::STANDARD.decode(
            v["content"]
                .as_str()
                .context("No content")?
                .replace('\n', ""),
        )?)
    }
    pub fn head(&self, slug: &str, rev: &str) -> Result<String> {
        let data = self.get(&format!("repos/{slug}/commits/{rev}"))?;
        let sha = data["sha"].as_str().context("No commit")?;
        ensure!(
            sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid revision"
        );
        Ok(sha.into())
    }
}
