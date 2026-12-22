mod doctor;
mod git;
mod github;
mod graph;
mod report;
mod verify;
use serde::Serialize;
use std::path::Path;
mod config;
mod release;
mod sync;
#[derive(Debug, Serialize)]
pub struct Finding {
    pub code: String,
    pub level: String,
    pub path: String,
    pub message: String,
    pub recommendation: String,
}
impl Finding {
    pub fn new(
        code: &str,
        level: &str,
        path: impl AsRef<Path>,
        message: impl Into<String>,
        recommendation: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            level: level.into(),
            path: path.as_ref().display().to_string(),
            message: message.into(),
            recommendation: recommendation.into(),
        }
    }
}
#[derive(Default, clap::Args)]
struct Options {
    /// Run make verify instead of the quick template check
    #[arg(long)]
    full: bool,
    /// Select one declared repository
    #[arg(long)]
    repo: Option<String>,
    /// Limit concurrent jobs
    #[arg(long)]
    jobs: Option<usize>,
    /// Limit concurrent full Make checks within the worker pool
    #[arg(long)]
    heavy_jobs: Option<usize>,
}
#[cfg(test)]
mod integration {
    use super::*;
    #[test]
    fn offline_two_projects() {
        let src = std::env::var_os("REFERENCE_TEST_TREE").map(std::path::PathBuf::from);
        let mut tree = sync::Tree::default();
        for p in release::REQUIRED {
            let bytes = src.as_ref().map_or_else(
                || b"test".to_vec(),
                |dir| std::fs::read(dir.join(p)).unwrap(),
            );
            tree.files.insert(p.into(), bytes);
        }
        release::fixture("0.1.0", &"a".repeat(40), &tree);
        let release = release::latest().unwrap();
        tree.files.insert("CLAUDE.md".into(), b"second".to_vec());
        release::fixture("0.2.0", &"b".repeat(40), &tree);
        let newer = release::latest().unwrap();
        for name in ["alpha", "beta"] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join(name);
            std::fs::create_dir(&root).unwrap();
            let go = || run(&root, &release, Command::Sync);
            assert_eq!(go().unwrap(), 0);
            let cfg = std::fs::read_to_string(root.join("agent.toml")).unwrap();
            assert!(cfg.contains(name));
            let custom = root.join(".agents/rules/project.md");
            std::fs::write(&custom, name).unwrap();
            assert_eq!(go().unwrap(), 0);
            assert_eq!(std::fs::read_to_string(custom).unwrap(), name);
            let diagnose = || run(&root, &release, Command::Doctor(Options::default()));
            assert_eq!(diagnose().unwrap(), 0);
            std::fs::remove_file(root.join("CLAUDE.md")).unwrap();
            assert_eq!(diagnose().unwrap(), 1);
            assert_eq!(go().unwrap(), 0);
            assert_eq!(diagnose().unwrap(), 0);
            let history = root.join("kanban/archive/4-done/history.md");
            fs::write(&history, name).unwrap();
            assert_eq!(run(&root, &newer, Command::Sync).unwrap(), 0);
            let upgraded = sync::local(&root).unwrap().unwrap();
            assert!(upgraded.contains(name) && upgraded.contains("0.2.0"));
            assert_eq!(fs::read_to_string(history).unwrap(), name);
            assert_eq!(
                fs::read_to_string(root.join(".agents/rules/project.md")).unwrap(),
                name
            );
            let full = || {
                run(
                    &root,
                    &newer,
                    Command::Doctor(Options {
                        full: true,
                        ..Options::default()
                    }),
                )
            };
            assert_eq!(full().unwrap(), 0);
            fs::create_dir(root.join("src/unregistered")).unwrap();
            assert_eq!(full().unwrap(), 1);
        }
    }
}
use anyhow::{Context, Result, ensure};
use clap::Parser;
use std::fs;
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Action,
}
#[derive(clap::Subcommand)]
enum Action {
    Graph(graph::GraphArgs),
    /// Validate a local agent-workspace checkout without installing it
    CheckReference {
        /// Require approved binary digest formats for both platforms
        #[arg(long)]
        release: bool,
    },
    #[command(flatten)]
    Workspace(Command),
}
#[derive(clap::Subcommand)]
enum Command {
    /// Install or reconcile the reference workspace
    Sync,
    /// Diagnose workspace drift and repository health
    Doctor(Options),
}
fn run(root: &Path, rel: &release::Release, cmd: Command) -> Result<u8> {
    let lock = fs::File::open(root)?;
    match cmd {
        Command::Sync => fs2::FileExt::try_lock_exclusive(&lock),
        Command::Doctor(_) => fs2::FileExt::try_lock_shared(&lock),
    }
    .context("Workspace busy")?;
    struct Guard(fs::File);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = fs2::FileExt::unlock(&self.0);
        }
    }
    let _guard = Guard(lock);
    let raw = sync::local(root)?;
    match cmd {
        Command::Sync => {
            let old;
            let prior = match raw {
                None => {
                    old = sync::Tree::default();
                    &old
                }
                Some(ref s) => {
                    let c = config::parse(s)?;
                    if c.workspace.version == rel.version {
                        &rel.tree
                    } else {
                        old = release::previous(&c.workspace.version)?;
                        &old
                    }
                }
            };
            let n = sync::apply(root, prior, &rel.tree, &rel.version, raw.as_deref(), None)?;
            println!("Workspace {}: {n} changes", rel.version);
            Ok(0)
        }
        Command::Doctor(opts) => {
            let raw = raw.context("Missing agent.toml. Run agent-cli sync first.")?;
            let start = std::time::Instant::now();
            let out = report::directory(root)?;
            let (mut findings, lang) = match config::parse(&raw) {
                Ok(c) => (doctor::run(root, &c, rel, &opts, &out)?, c.project.language),
                Err(e) => {
                    let msg = e.to_string();
                    let code = if msg.contains("CFG004") {
                        "CFG004"
                    } else {
                        "CFG001"
                    };
                    let level = if raw.parse::<toml::Table>().is_err() {
                        "critical"
                    } else {
                        "error"
                    };
                    (
                        vec![Finding::new(
                            code,
                            level,
                            "agent.toml",
                            msg,
                            "Correct the workspace configuration.",
                        )],
                        "en".into(),
                    )
                }
            };
            findings.sort_by(|a, b| {
                (&a.path, &a.code, &a.message).cmp(&(&b.path, &b.code, &b.message))
            });
            report::write(&out, &mut findings, &lang, rel, opts.full, start.elapsed())
        }
    }
}
fn start() -> Result<u8> {
    let command = match Cli::parse().command {
        Action::Graph(args) => return graph::run(args),
        Action::CheckReference { release } => {
            return match release::check_reference(&std::env::current_dir()?, release) {
                Ok(()) => {
                    println!("Reference validation passed");
                    Ok(0)
                }
                Err(e) => {
                    eprintln!("Invalid reference: {e:#}");
                    Ok(1)
                }
            };
        }
        Action::Workspace(command) => command,
    };
    if let Command::Doctor(opts) = &command {
        ensure!(
            opts.jobs != Some(0) && opts.heavy_jobs != Some(0),
            "Concurrency limits must be positive"
        );
    }
    let reference=release::latest().context("Cannot verify the latest agent-workspace release. Check connectivity and release availability.")?;
    run(&std::env::current_dir()?, &reference, command)
}
fn main() -> std::process::ExitCode {
    match start() {
        Ok(code) => code.into(),
        Err(e) => {
            eprintln!("critical: {e:#}");
            2.into()
        }
    }
}
