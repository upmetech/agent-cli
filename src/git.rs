use crate::Finding;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

type Remote<'a> = dyn Fn(&str) -> anyhow::Result<Value> + 'a;

fn git(repo: &Path, args: &[&str]) -> Option<String> {
    let mut command = Command::new("git");
    // A read-only status can still invoke clean filters to compare files with the index.
    if args.first() == Some(&"status") {
        let config = git(repo, &["config", "--null", "--name-only", "--list"])?;
        for key in config.split_terminator('\0') {
            if let Some((driver, field)) = key.rsplit_once('.')
                && driver.starts_with("filter.")
                && matches!(field, "clean" | "process" | "required")
            {
                let value = if field == "required" { "false" } else { "" };
                command.arg("-c").arg(format!("{key}={value}"));
            }
        }
    }
    let out = command
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .env("GIT_ALLOW_PROTOCOL", "")
        .current_dir(repo)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn gap(repo: &Path, what: &str) -> Finding {
    Finding::new(
        "GIT001",
        "warning",
        repo,
        format!("NOT RUN: incomplete or unavailable {what}"),
        "Check local Git state and GitHub read access, then retry.",
    )
}

#[derive(Default)]
struct Branch {
    local: Option<String>,
    upstream: String,
    remote: Option<String>,
    activity: i64,
    worktree: Option<PathBuf>,
    incomplete: bool,
}

fn reflog(repo: &Path, name: &str) -> i64 {
    git(
        repo,
        &["reflog", "show", "-1", "--format=%gD", "--date=unix", name],
    )
    .and_then(|s| s.trim().strip_suffix('}')?.rsplit_once('{')?.1.parse().ok())
    .unwrap_or_default()
}

fn inspect_tree(path: &Path, findings: &mut Vec<Finding>) -> Option<i64> {
    let dir = PathBuf::from(git(path, &["rev-parse", "--absolute-git-dir"])?.trim_end());
    for operation in [
        "MERGE_HEAD",
        "REBASE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "BISECT_LOG",
        "rebase-apply",
        "rebase-merge",
        "sequencer",
        "index.lock",
    ] {
        if dir.join(operation).exists() {
            findings.push(Finding::new(
                "GIT003",
                "warning",
                path,
                format!("Git operation marker {operation} present"),
                "Inspect git status and coordinate with the worktree owner.",
            ));
        }
    }
    let status = git(
        path,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--ignore-submodules=all",
        ],
    )?;
    if !status.is_empty() {
        findings.push(Finding::new(
            "GIT004",
            "warning",
            path,
            "Worktree has uncommitted changes",
            "Review staged, unstaged and untracked files before switching branches.",
        ));
    }
    let mut latest = reflog(path, "HEAD");
    for row in status.split_terminator('\0') {
        let name = row.get(3..)?;
        if name.split('/').any(|part| {
            matches!(
                part,
                "build"
                    | "target"
                    | "dist"
                    | "node_modules"
                    | ".dart_tool"
                    | ".next"
                    | "coverage"
                    | "__pycache__"
            )
        }) {
            continue;
        }
        match fs::symlink_metadata(path.join(name)) {
            Ok(meta) => {
                latest = latest.max(DateTime::<Utc>::from(meta.modified().ok()?).timestamp())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    Some(latest)
}

type Branches = BTreeMap<String, Branch>;

fn local_branches(repo: &Path, default: Option<&str>, findings: &mut Vec<Finding>) -> Branches {
    let mut branches = Branches::new();
    if let Some(list) = git(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname:strip=2)%09%(objectname)%09%(committerdate:unix)%09%(upstream)",
            "refs/heads/",
        ],
    ) {
        for line in list.lines() {
            let fields: Vec<_> = line.split('\t').collect();
            if let [name, sha, time, upstream] = fields.as_slice() {
                let stamp: i64 = time.parse().unwrap_or_default();
                branches.insert(
                    name.to_string(),
                    Branch {
                        local: Some(sha.to_string()),
                        upstream: upstream.to_string(),
                        activity: stamp.max(reflog(repo, &format!("refs/heads/{name}"))),
                        ..Default::default()
                    },
                );
            }
        }
        if let Some(name) = default
            && !branches.contains_key(name)
        {
            findings.push(Finding::new(
                "GIT002",
                "warning",
                repo,
                format!("Default branch {name} is missing locally"),
                "Check the clone and default branch.",
            ));
        }
    } else {
        findings.push(gap(repo, "local branches"));
    }
    let Some(list) = git(repo, &["worktree", "list", "--porcelain", "-z"]) else {
        findings.push(gap(repo, "worktree list"));
        for b in branches.values_mut() {
            b.incomplete = true;
        }
        return branches;
    };
    for entry in list.split("\0\0") {
        let mut fields = entry.split('\0');
        let Some(raw) = fields.next().and_then(|s| s.strip_prefix("worktree ")) else {
            continue;
        };
        let path = Path::new(raw);
        let name = fields.find_map(|s| s.strip_prefix("branch refs/heads/"));
        if name.is_none()
            || (path.canonicalize().ok() == repo.canonicalize().ok()
                && default.is_some()
                && name != default)
        {
            findings.push(Finding::new(
                "GIT002",
                "warning",
                path,
                format!("Worktree branch is {}", name.unwrap_or("detached HEAD")),
                "Check the intended branch and keep the main clone on the default branch.",
            ));
        }
        let activity = if !path.join(".git").exists() || entry.contains("\0prunable ") {
            findings.push(Finding::new(
                "GIT005",
                "warning",
                path,
                "Registered worktree is missing or prunable",
                "Check its location and owner before repairing the registration.",
            ));
            None
        } else {
            let time = inspect_tree(path, findings);
            if time.is_none() {
                findings.push(gap(path, "worktree status"));
            }
            time
        };
        if let Some(branch) = name.and_then(|n| branches.get_mut(n)) {
            branch.worktree = Some(path.into());
            branch.incomplete = activity.is_none();
            branch.activity = branch.activity.max(activity.unwrap_or_default());
        }
    }
    branches
}

fn valid_sha(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|s| s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit()))
}

fn remote_heads(data: &Value) -> Option<BTreeMap<&str, &str>> {
    data.as_array()?
        .iter()
        .map(|b| Some((b["name"].as_str()?, valid_sha(&b["commit"]["sha"])?)))
        .collect()
}

fn pulls<'a>(slug: &str, data: &'a Value) -> Option<BTreeMap<&'a str, Vec<&'a Value>>> {
    let mut result = BTreeMap::new();
    for pr in data.as_array()? {
        let head = &pr["head"];
        if let Some(source) = head["repo"]["full_name"].as_str() {
            if !source.eq_ignore_ascii_case(slug) {
                continue;
            }
        } else if head.get("repo").is_some_and(Value::is_null) {
            // A deleted fork cannot be the repository being audited.
            continue;
        } else {
            return None;
        }
        if !matches!(pr["state"].as_str(), Some("open" | "closed")) || pr.get("merged_at").is_none()
        {
            return None;
        }
        valid_sha(&head["sha"])?;
        result
            .entry(head["ref"].as_str()?)
            .or_insert_with(Vec::new)
            .push(pr);
    }
    Some(result)
}

fn commit_time(repo: &Path, base: &str, sha: &str, remote: &Remote<'_>) -> Option<i64> {
    if let Some(time) = git(repo, &["show", "-s", "--format=%ct", sha]) {
        return time.trim().parse().ok();
    }
    let data = remote(&format!("{base}/commits/{sha}")).ok()?;
    Some(
        DateTime::parse_from_rfc3339(data["commit"]["committer"]["date"].as_str()?)
            .ok()?
            .timestamp(),
    )
}

fn compare(
    repo: &Path,
    base: &str,
    local: &str,
    upstream: &str,
    remote: &Remote<'_>,
) -> Option<(u64, u64)> {
    let range = format!("{local}...{upstream}");
    if let Some(counts) = git(repo, &["rev-list", "--left-right", "--count", &range]) {
        let mut fields = counts.split_whitespace();
        return Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?));
    }
    let data = remote(&format!("{base}/compare/{range}")).ok()?;
    Some((data["behind_by"].as_u64()?, data["ahead_by"].as_u64()?))
}

fn check_pr(repo: &Path, name: &str, branch: &Branch, prs: &[&Value], findings: &mut Vec<Finding>) {
    let open = prs.iter().find(|p| p["state"] == "open");
    let mut tips = vec![];
    if let Some(local) = branch.local.as_ref() {
        tips.push(("local", local));
    }
    if let Some(remote) = branch.remote.as_ref() {
        tips.push(("remote", remote));
    }
    for (location, sha) in tips {
        let matching = prs.iter().find(|p| p["head"]["sha"] == sha.as_str());
        let Some(pr) = open.or(matching).or(prs.first()) else {
            continue;
        };
        let (code, level, state, advice) = if open.is_some() {
            (
                "GIT007",
                "info",
                "has an open",
                "Review the pull request before making changes.",
            )
        } else if matching.is_none() {
            (
                "GIT009",
                "warning",
                "differs from the recorded head of closed",
                "Review subsequent or rewritten commits independently of the earlier PR.",
            )
        } else if !pr["merged_at"].is_null() {
            (
                "GIT008",
                "warning",
                "still points at the head of merged",
                "Review the remaining branch with its owner, including any squash merge.",
            )
        } else {
            (
                "GIT007",
                "warning",
                "matches closed, unmerged",
                "Confirm whether this work is still needed.",
            )
        };
        findings.push(Finding::new(
            code,
            level,
            repo,
            format!(
                "{location} branch {name} ({sha}) {state} PR #{} (head {})",
                pr["number"],
                pr["head"]["sha"].as_str().unwrap_or_default()
            ),
            advice,
        ));
    }
}

pub fn audit(
    repo: &Path,
    slug: &str,
    branch_days: u64,
    worktree_days: u64,
    remote: &Remote<'_>,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    let base = format!("repos/{slug}");
    let metadata = remote(&base).unwrap_or_default();
    let default = metadata["default_branch"].as_str();
    if default.is_none() {
        findings.push(gap(repo, "default branch"));
    }
    let mut branches = local_branches(repo, default, &mut findings);
    let list = remote(&format!("{base}/branches?per_page=100")).unwrap_or_default();
    let heads = remote_heads(&list)
        .filter(|map| !map.is_empty() && default.is_none_or(|name| map.contains_key(name)));
    if let Some(heads) = &heads {
        for (&name, &sha) in heads {
            branches.entry(name.into()).or_default().remote = Some(sha.into());
        }
    } else {
        findings.push(gap(repo, "remote branches"));
    }
    let data = remote(&format!("{base}/pulls?state=all&per_page=100")).unwrap_or_default();
    let by_name = pulls(slug, &data);
    if by_name.is_none() {
        findings.push(gap(repo, "pull requests"));
    }
    let now = Utc::now().timestamp();
    for (name, branch) in branches {
        if let Some(local) = branch.local.as_deref() {
            let upstream = branch.upstream.strip_prefix("refs/remotes/origin/");
            if upstream.is_none() {
                findings.push(Finding::new(
                    "GIT006",
                    "warning",
                    repo,
                    format!("{name} has no origin upstream"),
                    "Check for unpublished work and confirm the intended tracking branch.",
                ));
            }
            if let Some(heads) = &heads {
                let target = upstream.unwrap_or(&name);
                match heads.get(target) {
                    None => findings.push(Finding::new(
                        "GIT006",
                        "warning",
                        repo,
                        format!("{name} ({local}) has no remote branch origin/{target}"),
                        "Check for a removed upstream and preserve any unpublished commits.",
                    )),
                    Some(&sha) if sha != local => {
                        let description = format!("{name} vs origin/{target}");
                        match compare(repo, &base, local, sha, remote) {
                            Some((ahead, behind)) => findings.push(Finding::new(
                                "GIT012",
                                "warning",
                                repo,
                                format!("{description}: {ahead} ahead, {behind} behind"),
                                "Review unpublished commits and incoming changes before synchronizing.",
                            )),
                            None => findings.push(gap(
                                repo,
                                &format!("commit counts for {description} ({local} vs {sha})"),
                            )),
                        }
                    }
                    _ => {}
                }
            }
        } else {
            findings.push(Finding::new(
                "GIT013",
                "info",
                repo,
                format!("Remote branch {name} has no local branch"),
                "Use GitHub to review remote activity.",
            ));
        }
        let Some(by_name) = &by_name else { continue };
        if let Some(prs) = by_name.get(name.as_str()) {
            check_pr(repo, &name, &branch, prs, &mut findings);
            continue;
        }
        if default.is_none()
            || default == Some(name.as_str())
            || branch.incomplete
            || heads.is_none()
        {
            continue;
        }
        let mut last = branch.activity;
        if let Some(sha) = branch.remote.as_deref()
            && Some(sha) != branch.local.as_deref()
        {
            let Some(time) = commit_time(repo, &base, sha, remote) else {
                findings.push(gap(repo, &format!("commit date for {name}")));
                continue;
            };
            last = last.max(time);
        }
        if last <= 0 {
            findings.push(gap(repo, &format!("activity for {name}")));
            continue;
        }
        let age = now.saturating_sub(last).max(0) as u64 / 86400;
        let advice = "Confirm activity with the owner. Age alone does not justify removal.";
        if age >= branch_days {
            let message = format!(
                "Branch {name}: no PR and no observed activity for {age} days (limit {branch_days})"
            );
            findings.push(Finding::new("GIT010", "warning", repo, message, advice));
        }
        if let Some(path) = branch.worktree
            && age >= worktree_days
        {
            let message = format!(
                "Worktree for {name}: no PR and no observed activity for {age} days (limit {worktree_days})"
            );
            findings.push(Finding::new("GIT011", "warning", path, message, advice));
        }
    }
    findings
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, process::Command};

    fn run(repo: &Path, args: &[&str], days: i64) -> String {
        let date = format!("{} +0000", chrono::Utc::now().timestamp() - days * 86400);
        let output = Command::new("git")
            .current_dir(repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .args([
                "-c",
                "user.name=Tester",
                "-c",
                "user.email=test@example.org",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }
    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-b", "main"], 30);
        fs::write(repo.join("tracked"), "content").unwrap();
        fs::write(repo.join(".gitignore"), "ignored\n").unwrap();
        run(repo, &["add", "."], 30);
        run(repo, &["commit", "-m", "base"], 30);
        run(
            repo,
            &[
                "worktree",
                "add",
                "-b",
                "topic",
                repo.join("linked tree").to_str().unwrap(),
            ],
            10,
        );
        dir
    }
    fn scan(repo: &Path, prs: Value, days: u64, worktree_days: u64) -> Vec<Finding> {
        let sha = run(repo, &["rev-parse", "main"], 0);
        audit(
            repo,
            "test/demo",
            days,
            worktree_days,
            &|route| match route {
                "repos/test/demo" => Ok(json!({"default_branch":"main"})),
                "repos/test/demo/branches?per_page=100" => Ok(
                    json!([{"name":"main","commit":{"sha":sha}},{"name":"remote-only","commit":{"sha":sha}}]),
                ),
                "repos/test/demo/pulls?state=all&per_page=100" if !prs.is_null() => Ok(prs.clone()),
                _ => anyhow::bail!("unavailable"),
            },
        )
    }
    fn has(results: &[Finding], code: &str, needle: &str) -> bool {
        results
            .iter()
            .any(|f| f.code == code && f.message.contains(needle))
    }
    #[test]
    fn activity_combines_branch_creation_reflog_and_edits() {
        let dir = fixture();
        let repo = dir.path();
        let wt = repo.join("linked tree");
        fs::write(wt.join("ignored"), "skip").unwrap();
        fs::create_dir(wt.join("target")).unwrap();
        fs::write(wt.join("target/build"), "skip").unwrap();
        let findings = scan(repo, json!([]), 7, 21);
        assert!(has(&findings, "GIT010", "topic"), "{findings:?}");
        assert!(has(&findings, "GIT010", "remote-only"));
        assert!(!has(&findings, "GIT010", "main"));
        assert!(!has(&findings, "GIT011", "topic"));
        let findings = scan(repo, json!([]), 14, 7);
        assert!(!has(&findings, "GIT010", "topic"));
        assert!(has(&findings, "GIT011", "topic"));
        for name in ["new", "tracked"] {
            fs::write(wt.join(name), "fresh").unwrap();
            let findings = scan(repo, json!([]), 7, 7);
            assert!(!has(&findings, "GIT010", "topic"));
            assert!(!has(&findings, "GIT011", "topic"));
            fs::remove_file(wt.join(name)).unwrap();
        }
        run(&wt, &["reset", "--hard", "HEAD"], 0);
        assert!(!has(&scan(repo, json!([]), 7, 7), "GIT010", "topic"));
    }
    #[test]
    fn pr_heads_and_failed_pages_are_distinct() {
        let dir = fixture();
        let repo = dir.path();
        let wt = repo.join("linked tree");
        let sha = run(repo, &["rev-parse", "main"], 0);
        let mut pr = json!({"number":42,"state":"open","merged_at":null,"head":{"repo":{"full_name":"test/demo"},"ref":"topic","sha":sha}});
        assert!(!has(&scan(repo, json!([pr]), 7, 7), "GIT010", "topic"));
        pr["state"] = json!("closed");
        pr["merged_at"] = json!("2025-01-01T00:00:00Z");
        assert!(has(&scan(repo, json!([pr]), 7, 7), "GIT008", "topic"));
        run(&wt, &["commit", "--allow-empty", "-m", "after squash"], 0);
        let findings = scan(repo, json!([pr]), 7, 7);
        assert!(has(&findings, "GIT009", "topic"));
        assert!(!has(&findings, "GIT008", "topic"));
        let findings = scan(repo, Value::Null, 7, 7);
        assert!(has(&findings, "GIT001", "pull"));
        assert!(!has(&findings, "GIT010", "remote-only"));
    }

    #[test]
    fn read_only_divergence_and_missing_worktree() {
        let dir = fixture();
        let repo = dir.path();
        let wt = repo.join("linked tree");
        run(&wt, &["commit", "--allow-empty", "-m", "local"], 0);
        run(repo, &["commit", "--allow-empty", "-m", "remote"], 0);
        let remote_sha = run(repo, &["rev-parse", "main"], 0);
        run(
            repo,
            &["remote", "add", "origin", "https://example.org/test/demo"],
            0,
        );
        run(
            repo,
            &["update-ref", "refs/remotes/origin/topic", &remote_sha],
            0,
        );
        run(
            repo,
            &["branch", "--set-upstream-to=origin/topic", "topic"],
            0,
        );
        fs::remove_dir_all(&wt).unwrap();
        let refs = run(repo, &["show-ref"], 0);
        let index = fs::read(repo.join(".git/index")).unwrap();
        let scan = |list: Value| {
            audit(repo, "test/demo", 14, 14, &|route| match route {
                "repos/test/demo" => Ok(json!({"default_branch":"main"})),
                "repos/test/demo/branches?per_page=100" => Ok(list.clone()),
                "repos/test/demo/pulls?state=all&per_page=100" => Ok(json!([])),
                _ => anyhow::bail!("unexpected"),
            })
        };
        let main = json!({"name":"main","commit":{"sha":remote_sha}});
        let topic = json!({"name":"topic","commit":{"sha":remote_sha}});
        let findings = scan(json!([main, topic]));
        assert!(
            has(&findings, "GIT012", "1 ahead, 1 behind"),
            "{findings:?}"
        );
        assert!(has(&findings, "GIT005", "missing"));
        assert!(has(
            &scan(json!([main])),
            "GIT006",
            "no remote branch origin/topic"
        ));
        let partial = scan(json!([]));
        assert!(has(&partial, "GIT001", "remote branches"));
        assert!(!has(&partial, "GIT006", "no remote branch"));
        assert_eq!(refs, run(repo, &["show-ref"], 0));
        assert_eq!(index, fs::read(repo.join(".git/index")).unwrap());
    }

    #[test]
    fn status_does_not_run_repository_clean_filters() {
        let dir = fixture();
        let repo = dir.path();
        run(
            repo,
            &["config", "filter.demo.clean", "touch unexpected && cat"],
            0,
        );
        fs::write(repo.join(".gitattributes"), "tracked filter=demo\n").unwrap();
        fs::write(repo.join("tracked"), "changed").unwrap();
        let findings = scan(repo, json!([]), 14, 14);
        assert!(has(&findings, "GIT004", "uncommitted"));
        assert!(!repo.join("unexpected").exists());
    }
}
