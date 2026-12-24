mod cache;
mod dart;
mod discovery;
mod extract;
mod inputs;
mod query;
mod store;
mod typeorm;
mod visualize;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap as Map, BTreeSet as Set},
    fs,
    path::{Path, PathBuf},
};
fn hash(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn id(kind: &str, parts: &[&str]) -> String {
    let mut s = kind.to_owned();
    for p in parts {
        s.push(':');
        for b in p.bytes() {
            if b.is_ascii_alphanumeric() || b"._~-".contains(&b) {
                s.push(b as char)
            } else {
                s.push_str(&format!("%{b:02X}"))
            }
        }
    }
    s
}
#[derive(clap::Args)]
pub struct GraphArgs {
    #[command(subcommand)]
    command: Cmd,
    #[arg(long, global = true)]
    registry: Option<PathBuf>,
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[arg(long, global = true)]
    checkout: Vec<String>,
    #[arg(long, global = true)]
    json: bool,
    #[arg(long, global = true, default_value_t = 2)]
    depth: usize,
    #[arg(long,global=true,value_parser=["operations","services","data","schema"])]
    view: Option<String>,
    #[arg(long, global = true)]
    snapshot: Option<String>,
    #[arg(long, global = true)]
    cursor: Option<String>,
}
#[derive(clap::Subcommand)]
enum Cmd {
    Build,
    Screens,
    /// Write an offline screen waterfall and print its path.
    Visualize {
        /// Exact screen class or full screen ID.
        #[arg(long)]
        screen: String,
    },
    Status,
    Show {
        id: String,
    },
    Callers {
        id: String,
    },
    Coverage,
    Verify,
}
#[derive(Deserialize, Debug, Default)]
#[serde(default, deny_unknown_fields)]
struct Profile {
    discovery: Option<discovery::config::DiscoveryConfig>,
    services: Vec<Service>,
    applications: Vec<App>,
    databases: Map<String, String>,
    excluded: Map<String, String>,
    calls: Vec<Manual>,
}
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Service {
    key: String,
    repo: String,
    contracts: Vec<String>,
    #[serde(default)]
    clients: Map<String, String>,
    generator: Option<String>,
    typeorm: Option<typeorm::Config>,
}
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct App {
    key: String,
    repo: String,
    provider: String,
    contract: String,
    files: Vec<String>,
}
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Manual {
    from: String,
    target: String,
    method: String,
    path: String,
    reason: String,
    sources: Vec<Source>,
}
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Source {
    repo: String,
    file: String,
    line: usize,
    hash: String,
}
#[derive(Serialize, Deserialize, Default, Debug, Clone, PartialEq)]
struct Graph {
    nodes: Map<String, Value>,
    #[serde(rename = "localEdges")]
    edges: Map<String, Value>,
    diagnostics: Vec<Value>,
    uses: Vec<Value>,
    offers: Vec<Value>,
    #[serde(default)]
    skipped: Vec<Value>,
    evidence: Map<String, Value>,
}
impl Graph {
    fn node(&mut self, key: &str, kind: &str, props: Value) {
        let v = json!({"id":key,"type":kind,"properties":props});
        if self.nodes.get(key).is_some_and(|x| *x != v) {
            self.issue("conflict", key);
            return;
        }
        self.nodes.insert(key.into(), v);
    }
    fn edge(&mut self, a: &str, k: &str, b: &str, proof: Value) {
        let key = id(k, &[a, b]);
        let e = self
            .edges
            .entry(key.clone())
            .or_insert_with(|| json!({"id":key,"from":a,"type":k,"to":b,"proofs":[]}));
        let p = e["proofs"].as_array_mut().unwrap();
        if !p.contains(&proof) {
            p.push(proof)
        }
    }
    fn issue(&mut self, code: &str, item: &str) {
        self.diagnostics.push(json!({"code":code,"item":item}));
    }
    fn merge(&mut self, g: Self) {
        self.nodes.extend(g.nodes);
        self.edges.extend(g.edges);
        self.diagnostics.extend(g.diagnostics);
        self.uses.extend(g.uses);
        self.skipped.extend(g.skipped);
        self.offers.extend(g.offers);
        self.evidence.extend(g.evidence);
    }
}
pub fn run(args: GraphArgs) -> Result<u8> {
    let result = (|| {
        ensure!(
            args.cursor.is_none() || matches!(args.command, Cmd::Show { .. } | Cmd::Callers { .. }),
            "invalid_cursor"
        );
        let root = std::env::current_dir()?;
        let lock = fs::File::open(&root)?;
        fs2::FileExt::try_lock_shared(&lock)?;
        for _ in 0..2 {
            let inputs = inputs::capture(&root, &args)?;
            if let Some((v, code)) = store::execute(&root, &args, &inputs)? {
                if matches!(args.command, Cmd::Visualize { .. }) {
                    let path = visualize::write(&root, &v)?;
                    if !args.json {
                        println!("{}", path.display());
                        return Ok(code);
                    }
                    eprintln!("{}", path.display());
                }
                if args.json {
                    println!("{v}")
                } else {
                    if matches!(args.command, Cmd::Build) {
                        println!(
                            "{} · {} · {} nodes · {} edges · {} diagnostics",
                            v["snapshotId"],
                            v["completeness"],
                            v["nodes"].as_array().unwrap().len(),
                            v["coverage"]["edges"],
                            v["diagnostics"].as_array().unwrap().len()
                        );
                    } else {
                        query::print(&v)
                    }
                }
                return Ok(code);
            }
        }
        anyhow::bail!("inputs_changed")
    })();
    match result {
        Err(e) if args.json => {
            let msg = e.to_string();
            let code = match msg.as_str() {
                "ambiguous_screen" | "baseline_missing" | "inputs_changed" | "unknown_id"
                | "busy" | "registry_mismatch" | "invalid_origin" | "invalid_path"
                | "invalid_profile" | "invalid_checkout" | "invalid_registry"
                | "invalid_cursor" | "invalid_snapshot" => msg.as_str(),
                _ => "graph_error",
            };
            println!("{}", json!({"schemaVersion":"graph.v1","error":code}));
            Ok(2)
        }
        r => r,
    }
}
