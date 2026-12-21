use crate::Finding;
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    ffi::{CString, OsStr},
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    os::fd::{AsRawFd, FromRawFd},
    os::unix::{
        ffi::OsStrExt,
        fs::{OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Component, Path},
    process::{Command, ExitStatus, Stdio},
    sync::LazyLock,
    time::{Duration, Instant},
};

fn command(program: &str, cwd: &Path, home: &Path) -> Command {
    let mut cmd = Command::new(program);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let absolute = std::env::split_paths(&path).filter(|p| p.is_absolute());
    cmd.env_clear()
        .env("PATH", std::env::join_paths(absolute).unwrap_or_default())
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn execute(cmd: &mut Command, limit: Duration) -> Result<Option<ExitStatus>> {
    let start = Instant::now();
    let mut child = cmd.process_group(0).spawn()?;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if start.elapsed() >= limit {
            // SAFETY: this unreaped child leads its own group, so its PID cannot be reused.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            child.wait()?;
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn git(cwd: &Path, home: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut stdout = tempfile::tempfile_in(home)?;
    let mut cmd = command("git", cwd, home);
    cmd.env(
        "GIT_ALLOW_PROTOCOL",
        if args.first() == Some(&"clone") {
            "file"
        } else {
            ""
        },
    )
    .env("GIT_NO_LAZY_FETCH", "1")
    .args([
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
    ])
    .args(args)
    .stdout(stdout.try_clone()?);
    ensure!(
        execute(&mut cmd, Duration::from_secs(120))?.is_some_and(|s| s.success()),
        "Git snapshot failed"
    );
    stdout.rewind()?;
    let mut bytes = Vec::new();
    stdout.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn regular(path: &Path) -> std::io::Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::other("expected regular file"));
    }
    Ok(f)
}

fn copy_entry(repo: &Path, dest: &Path, path: &Path) -> Result<()> {
    ensure!(
        path.components().all(|c| matches!(c, Component::Normal(_)))
            && !path
                .components()
                .any(|c| c.as_os_str().eq_ignore_ascii_case(".git")),
        "unsafe checkout path"
    );
    // A recursive $(MAKE) can otherwise pick a higher-priority entry file.
    if path
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("Makefile.project"))
        || path.as_os_str().eq_ignore_ascii_case("GNUmakefile")
        || path == Path::new("makefile")
    {
        return Ok(());
    }
    // Resolve each component relative to an open directory. A concurrent
    // replacement of an ancestor cannot redirect reads through a symlink.
    let mut input = File::open(repo)?;
    for part in path.components() {
        let name = CString::new(part.as_os_str().as_bytes())?;
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
        // SAFETY: input and the NUL-terminated name live through openat.
        let fd = unsafe { libc::openat(input.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::NotFound {
                return Ok(());
            } // local deletion
            return Err(error).context("Unsafe or unreadable checkout input");
        }
        // SAFETY: successful openat returned a new descriptor owned by us.
        input = unsafe { File::from_raw_fd(fd) };
    }
    ensure!(
        input.metadata()?.is_file(),
        "Expected regular checkout input"
    );
    let dst = dest.join(path);
    fs::create_dir_all(dst.parent().unwrap())?;
    let mut output = File::create_new(dst)?;
    std::io::copy(&mut input, &mut output)?;
    output.set_permissions(fs::Permissions::from_mode(
        input.metadata()?.permissions().mode() & 0o777,
    ))?;
    Ok(())
}

fn snapshot(repo: &Path, home: &Path, trusted: &[u8], data: &mut Value) -> Result<()> {
    ensure!(
        repo.join(".git").symlink_metadata()?.is_dir(),
        "expected canonical Git clone"
    );
    let head = git(repo, home, &["rev-parse", "HEAD"])?;
    let sha = std::str::from_utf8(&head)?.trim();
    data["sha"] = json!(sha);
    let dest = home.join("checkout");
    // No checkout filters, linked worktrees, shared objects, inherited hooks or remote URLs.
    git(
        home,
        home,
        &[
            "clone",
            "--template=",
            "--local",
            "--no-hardlinks",
            "--no-checkout",
            "--",
            repo.to_str().context("invalid repository path")?,
            "checkout",
        ],
    )?;
    ensure!(
        !dest.join(".git/objects/info/alternates").try_exists()?,
        "shared Git object store"
    );
    git(&dest, home, &["remote", "remove", "origin"])?;
    git(&dest, home, &["reset", "--mixed", sha])?;
    // A normal status in the original clone can execute its local clean
    // filters. Compare staged entries separately, then inspect the source
    // tree using only the isolated clone's index and configuration.
    let staged = git(
        repo,
        home,
        &[
            "diff-index",
            "--cached",
            "--no-ext-diff",
            "--name-only",
            sha,
            "--",
        ],
    )?;
    let work_tree = format!("--work-tree={}", repo.display());
    data["dirty"] = json!(
        !staged.is_empty()
            || !git(
                &dest,
                home,
                &[
                    &work_tree,
                    "status",
                    "--porcelain",
                    "-z",
                    "--ignore-submodules=all"
                ]
            )?
            .is_empty()
    );
    let paths = git(
        repo,
        home,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    for item in paths.split(|&b| b == 0).filter(|p| !p.is_empty()) {
        copy_entry(repo, &dest, Path::new(OsStr::from_bytes(item)))?;
    }
    ensure!(
        fs::read(dest.join("Makefile"))? == trusted,
        "Makefile changed during snapshot"
    );
    ensure!(
        git(repo, home, &["rev-parse", "HEAD"])? == head,
        "HEAD changed during snapshot"
    );
    Ok(())
}

fn redact(text: &str) -> String {
    static SECRET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)gh[pousr]_|github_pat_|authorization|bearer|password|passwd|secret|token|api[_-]?key|private key|://[^/\s]+@|AKIA[A-Z0-9]{16}").unwrap()
    });
    if SECRET.is_match(text) {
        "[redacted]".into()
    } else {
        text.to_owned()
    }
}

fn scrub(value: &mut Value) {
    match value {
        Value::String(s) => *s = redact(s),
        Value::Array(a) => a.iter_mut().for_each(scrub),
        Value::Object(o) => {
            for (k, mut v) in std::mem::take(o) {
                if redact(&k) == "[redacted]" {
                    continue;
                }
                scrub(&mut v);
                o.insert(k, v);
            }
        }
        _ => (),
    }
}

// Validate the small vocabulary used in the bundled schema, keeping the
// published contract and accepted check names/metrics in sync.
fn valid(schema: &Value, rule: &Value, value: &Value) -> bool {
    if let Some(reference) = rule["$ref"].as_str() {
        return reference
            .strip_prefix('#')
            .and_then(|pointer| schema.pointer(pointer))
            .is_some_and(|target| valid(schema, target, value));
    }
    if let Some(options) = rule["enum"].as_array() {
        return options.contains(value);
    }
    if let Some(expected) = rule.get("const") {
        return value == expected;
    }
    match rule["type"].as_str() {
        Some("object") => value.as_object().is_some_and(|obj| {
            let Some(fields) = rule["properties"].as_object() else {
                return true;
            };
            rule["required"]
                .as_array()
                .unwrap()
                .iter()
                .all(|k| obj.contains_key(k.as_str().unwrap()))
                && obj
                    .iter()
                    .all(|(k, v)| fields.get(k).is_some_and(|r| valid(schema, r, v)))
        }),
        Some("array") => value
            .as_array()
            .is_some_and(|a| a.iter().all(|v| valid(schema, &rule["items"], v))),
        Some("integer") => value.is_u64(),
        Some("string") => value.as_str().is_some_and(|s| !s.is_empty()),
        _ => false,
    }
}

fn report(path: &Path) -> Result<Option<Value>> {
    let file = match regular(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut bytes = Vec::new();
    file.take(4_194_305).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 4_194_304, "oversized report");
    let schema: Value = serde_json::from_str(include_str!("../schema/verify.schema.json"))?;
    let mut value = serde_json::from_slice(&bytes)?;
    ensure!(valid(&schema, &schema, &value), "invalid report");
    scrub(&mut value);
    Ok(Some(value))
}

fn save(path: &Path, bytes: &[u8]) -> Result<()> {
    File::create_new(path)?.write_all(bytes)?;
    Ok(())
}

fn verify(
    repo: &Path,
    trusted: &[u8],
    templated: bool,
    full: bool,
    out: &Path,
    data: &mut Value,
) -> Result<()> {
    let mut bytes = Vec::new();
    regular(&repo.join("Makefile"))
        .context("Missing or unsafe Makefile")?
        .take(trusted.len() as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes == trusted, "Makefile differs from trusted source");
    let text = std::str::from_utf8(trusted)?;
    for target in ["verify", "verify-template"] {
        if target == "verify-template" && !templated {
            continue;
        }
        let pattern = format!(r"(?m)^ *{}[ \t]*:([^=]|$)", target);
        ensure!(
            Regex::new(&pattern)?.is_match(text),
            "Missing explicit {target} target"
        );
    }
    if !full && !templated {
        data["reason"] = json!("Template exempt. Full verification requires --full.");
        return Ok(());
    }
    let target = if full { "verify" } else { "verify-template" };
    data["target"] = json!(target);
    let temp = tempfile::tempdir_in(out)?;
    let home = temp.path().canonicalize()?;
    let repo = repo.canonicalize()?;
    ensure!(
        !home.starts_with(&repo),
        "Output directory inside repository"
    );
    snapshot(&repo, &home, trusted, data)?;
    let mut log = tempfile::tempfile_in(&home)?;
    let report_path = home.join("report.json");
    let mut cmd = command("make", &home.join("checkout"), &home);
    // A tracked or untracked file named after a target must not satisfy it.
    cmd.args(["-B", "-f", "Makefile", target])
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?);
    if full {
        cmd.env("AGENT_REPORT_PATH", &report_path);
    }
    let start = Instant::now();
    let status = execute(&mut cmd, Duration::from_secs(if full { 1800 } else { 120 }))?;
    data["duration_ms"] = json!(start.elapsed().as_millis());
    data["exit_code"] = json!(status.and_then(|s| s.code()));
    data["status"] = json!(match status {
        None => "timeout",
        Some(s) if s.success() => "passed",
        _ => "failed",
    });
    let log_size = log.metadata()?.len();
    log.rewind()?;
    let mut raw = Vec::new();
    log.take(1_048_576).read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let mut clean = if text.contains("PRIVATE KEY") {
        "[redacted]".to_string()
    } else {
        text.lines().map(redact).collect::<Vec<_>>().join("\n")
    };
    if log_size > raw.len() as u64 {
        clean.push_str("\n[truncated]");
    }
    save(&out.join("make.log"), clean.as_bytes())?;
    data["log"] = json!("make.log");
    if full {
        match report(&report_path) {
            Ok(None) => (),
            Err(_) => data["report_status"] = json!("invalid"),
            Ok(Some(value)) => {
                let failed = value["status"] == "failed"
                    || value["checks"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|c| c["status"] == "failed");
                if failed && data["status"] == "passed" {
                    data["status"] = json!("failed");
                }
                data["report_status"] = json!("valid");
                data["report"] = value;
            }
        }
    }
    Ok(())
}

pub fn run(
    repo: &Path,
    trusted_makefile: &[u8],
    templated: bool,
    full: bool,
    out: &Path,
) -> Vec<Finding> {
    let mut data = json!({
        "status":"not_run", "target":null, "duration_ms":0, "sha":null,
        "dirty":null, "reason":null, "log":null, "exit_code":null,
        "report":null, "report_status":"absent"
    });
    let mut findings = Vec::new();
    let path = repo.join("Makefile");
    if let Err(e) = verify(repo, trusted_makefile, templated, full, out, &mut data) {
        data["reason"] = json!(redact(&e.to_string()));
        findings.push(Finding::new(
            "MAKE001",
            "error",
            &path,
            format!(
                "Verification incomplete: {}",
                data["reason"].as_str().unwrap()
            ),
            "Check the trusted Makefile, explicit targets and snapshot inputs.",
        ));
    } else if data["status"] == "not_run" {
        findings.push(Finding::new(
            "MAKE002",
            "info",
            &path,
            "NOT RUN: template exempt.",
            "Use --full to execute verify.",
        ));
    }
    if data["status"] == "failed" || data["status"] == "timeout" {
        findings.push(Finding::new(
            "MAKE003",
            "error",
            &path,
            format!(
                "make {}: {}",
                data["target"].as_str().unwrap(),
                data["status"].as_str().unwrap()
            ),
            "Inspect make.log and resolve the failing checks.",
        ));
    }
    if data["report_status"] == "invalid" {
        findings.push(Finding::new(
            "MAKE004",
            "error",
            &path,
            "Invalid verification report.",
            "Check schema/verify.schema.json and the 4 MiB limit.",
        ));
    }
    if save(&out.join("result.json"), data.to_string().as_bytes()).is_err() {
        findings.push(Finding::new(
            "MAKE005",
            "error",
            out,
            "Cannot save verification metadata.",
            "Check output directory permissions and available space.",
        ));
    }
    findings
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn fixture(makefile: &[u8]) -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        fs::write(repo.path().join("Makefile"), makefile).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["add", "Makefile"],
            vec![
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
                "commit",
                "-qm",
                "fixture",
            ],
        ] {
            assert!(
                command("git", repo.path(), repo.path())
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        repo
    }

    fn result(repo: &Path, trusted: &[u8], templated: bool, full: bool) -> Value {
        let out = tempfile::tempdir().unwrap();
        run(repo, trusted, templated, full, out.path());
        let bytes = fs::read(out.path().join("result.json")).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("ghp_supersecret"));
        if let Ok(log) = fs::read_to_string(out.path().join("make.log")) {
            assert!(!log.contains("supersecret"));
        }
        serde_json::from_slice(&bytes).unwrap()
    }

    #[test]
    fn protected_copy_has_git_and_local_changes_without_project_makefile() {
        let trusted=b"-include Makefile.project\nverify: verify-template\n\t@false\nverify-template:\n\t@git rev-parse HEAD && cat nested/file && echo modified >nested/file\n\t@echo token=supersecret\n";
        let repo = fixture(trusted);
        let root = repo.path();
        fs::write(root.join("Makefile.project"), "$(error project loaded)").unwrap();
        fs::write(root.join("GNUmakefile"), "$(error wrong entry)").unwrap();
        fs::create_dir(root.join("nested")).unwrap();
        fs::write(root.join("nested/file"), "local").unwrap();
        let data = result(root, trusted, true, false);
        assert_eq!(data["exit_code"], 0, "{data}");
        assert_eq!(data["dirty"], true);
        assert_eq!(data["report_status"], "absent");
        assert_eq!(
            fs::read_to_string(root.join("nested/file")).unwrap(),
            "local"
        );
        assert_eq!(result(root, trusted, false, false)["status"], "not_run");
    }

    #[test]
    fn rejects_drift_missing_target_and_nested_symlink() {
        let trusted = b"verify:\n\t@true\n";
        let repo = fixture(trusted);
        let root = repo.path();
        assert_eq!(result(root, trusted, true, false)["status"], "not_run");
        assert_eq!(
            result(root, b"verify:\n\t@true\n# drift", false, true)["status"],
            "not_run"
        );
        fs::create_dir(root.join("nested")).unwrap();
        symlink(root, root.join("nested/link")).unwrap();
        assert_eq!(result(root, trusted, false, true)["status"], "not_run");
    }

    #[test]
    fn failed_make_overrides_passing_json() {
        let trusted=br#"verify:
	@case "$$AGENT_REPORT_PATH" in /*) true;; *) false;; esac
	@echo '{"schema_version":1,"status":"passed","duration_ms":42,"checks":[{"id":"unseen","name":"new","status":"passed","duration_ms":5,"metrics":{"arbitrary":[4,"ghp_supersecret"]}}]}' >"$$AGENT_REPORT_PATH"
	@false
"#;
        let repo = fixture(trusted);
        let data = result(repo.path(), trusted, false, true);
        assert_eq!(data["status"], "failed", "{data}");
        assert_eq!(data["report_status"], "valid");
        assert_eq!(data["report"]["checks"][0]["metrics"]["arbitrary"][0], 4);
    }

    #[test]
    fn malformed_report_distinct_from_absent() {
        let trusted = b"verify:\n\t@echo '{}' >\"$$AGENT_REPORT_PATH\"\n";
        let repo = fixture(trusted);
        let data = result(repo.path(), trusted, false, true);
        assert_eq!(data["exit_code"], 0);
        assert_eq!(data["report_status"], "invalid");
    }

    #[test]
    fn stops_slow_process_group() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 10"]);
        assert!(
            execute(&mut cmd, std::time::Duration::from_millis(100))
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn full_execution_has_unique_paths_and_clean_git_snapshot() {
        let trusted=br#"verify:
	@git diff --exit-code HEAD
	@echo '{"schema_version":1,"status":"passed","duration_ms":0,"checks":[],"metrics":{"path":"'"$$AGENT_REPORT_PATH"'"}}' >"$$AGENT_REPORT_PATH"
"#;
        let repo = fixture(trusted);
        let once = || result(repo.path(), trusted, false, true);
        let (a, b) = std::thread::scope(|s| {
            let task = s.spawn(once);
            (once(), task.join().unwrap())
        });
        let c = once();
        for data in [&a, &b, &c] {
            assert_eq!(data["dirty"], false);
            assert_eq!(data["status"], "passed", "{data}");
            assert!(
                data["report"]["metrics"]["path"]
                    .as_str()
                    .unwrap()
                    .starts_with('/')
            );
        }
        assert_ne!(a["report"], b["report"]);
        assert_ne!(b["report"], c["report"]);
    }

    #[test]
    fn symlink_report_is_invalid() {
        let trusted = b"verify:\n\t@ln -s /dev/null \"$$AGENT_REPORT_PATH\"\n";
        let repo = fixture(trusted);
        assert_eq!(
            result(repo.path(), trusted, false, true)["report_status"],
            "invalid"
        );
    }

    #[test]
    fn local_git_filters_are_never_executed() {
        let trusted = b"verify:\n\t@true\n";
        let repo = fixture(trusted);
        let root = repo.path();
        fs::write(root.join(".gitattributes"), "Makefile filter=unsafe\n").unwrap();
        assert!(
            command("git", root, root)
                .args(["config", "filter.unsafe.clean", "touch marker && cat"])
                .status()
                .unwrap()
                .success()
        );
        std::thread::sleep(Duration::from_millis(20));
        fs::write(root.join("Makefile"), trusted).unwrap();
        assert_eq!(result(root, trusted, false, true)["status"], "passed");
        assert!(!root.join("marker").exists());
    }

    #[test]
    fn recursive_make_cannot_select_an_alternate_entry() {
        let trusted = b"verify:\n\t@$(MAKE) verify-template\nverify-template:\n\t@true\n";
        let repo = fixture(trusted);
        fs::write(repo.path().join("GNUmakefile"), "$(error wrong entry)").unwrap();
        assert_eq!(result(repo.path(), trusted, true, true)["status"], "passed");
    }

    #[test]
    fn file_named_after_target_does_not_skip_check() {
        let trusted = b"verify:\n\t@false\n";
        let repo = fixture(trusted);
        fs::write(repo.path().join("verify"), "").unwrap();
        assert_eq!(
            result(repo.path(), trusted, false, true)["status"],
            "failed"
        );
    }
}
