use super::*;
use std::{
    io::Write,
    process::{Command, Stdio},
};

pub(crate) fn candidate(file: &str) -> bool {
    if file.is_empty()
        || file.contains(['\n', '\r'])
        || file.split('/').any(|p| {
            p.starts_with('.')
                || matches!(
                    p,
                    "build"
                        | "dist"
                        | "vendor"
                        | "node_modules"
                        | "target"
                        | "tests"
                        | "test"
                        | "examples"
                        | "example"
                        | "fixtures"
                        | "__tests__"
                        | "coverage"
                        | "logs"
                        | "dumps"
                        | "secrets"
                )
        })
    {
        return false;
    }
    let name = file.rsplit('/').next().unwrap();
    let lc = name.to_ascii_lowercase();
    if [
        "secret",
        "credential",
        "private-key",
        "service-account",
        "google-services",
        "lock.json",
        ".spec.ts",
        ".test.ts",
        "_test.dart",
    ]
    .iter()
    .any(|p| lc.contains(p))
    {
        return false;
    }
    let in_dir = |dir: &str| file.split('/').any(|s| s == dir);
    match name {
        "pubspec.yaml" | "package.json" | "go.mod" | "tsconfig.json" | "upme-gen.yaml"
        | "upme-gen.yml" => true,
        _ if name.ends_with(".dart") => {
            in_dir("lib") && !name.ends_with(".g.dart") && !name.ends_with(".freezed.dart")
        }
        _ if name.ends_with(".ts") => !name.ends_with(".d.ts"),
        _ => {
            matches!(name.rsplit('.').next(), Some("json" | "yaml" | "yml"))
                && ([
                    "api",
                    "api-spec",
                    "contracts",
                    "openapi",
                    "swagger",
                    "specs",
                ]
                .iter()
                .any(|d| in_dir(d))
                    || lc.contains("swagger")
                    || lc.contains("openapi")
                    || !file.contains('/'))
        }
    }
}
pub(crate) fn scan(
    base: &Path,
    files: &Set<String>,
    issues: &mut Vec<String>,
    repo: &str,
) -> Result<Set<String>> {
    let mut out = Set::new();
    let mut bytes = 0;
    for f in files.iter().filter(|f| candidate(f)) {
        let p = inputs::safe(base, Path::new(f))?;
        if !p.is_file() {
            continue;
        }
        if p.ancestors()
            .skip(1)
            .take_while(|d| *d != base)
            .any(|d| d.join(".git").exists())
        {
            continue;
        }
        let len = p.metadata()?.len();
        if len > 16777216 || bytes + len > 268435456 || f.split('/').count() > 48 {
            issues.push(format!("{repo}/{f}:budget"));
            continue;
        }
        bytes += len;
        out.insert(f.clone());
    }
    Ok(out)
}

// Feed small batches to Git. Never run clean filters on application files.
pub(crate) fn dirty(
    base: &Path,
    paths: &Map<String, String>,
    tracked: &Map<String, String>,
) -> Result<Map<String, Value>> {
    let names = paths.keys().collect::<Vec<_>>();
    let mut out = Map::new();
    for batch in names.chunks(128) {
        let mut proc = Command::new("git")
            .current_dir(base)
            .args([
                "-c",
                "core.fsmonitor=false",
                "hash-object",
                "--no-filters",
                "--stdin-paths",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut stdin = proc.stdin.take().context("invalid_checkout")?;
        for f in batch {
            writeln!(stdin, "{}", serde_json::to_string(f)?)?;
        }
        drop(stdin);
        let result = proc.wait_with_output()?;
        let text = String::from_utf8(result.stdout)?;
        ensure!(
            result.status.success() && text.lines().count() == batch.len(),
            "invalid_checkout"
        );
        for (name, oid) in batch.iter().zip(text.lines()) {
            out.insert(
                (*name).clone(),
                json!(tracked.get(*name).map(String::as_str) != Some(oid)),
            );
        }
    }
    Ok(out)
}
