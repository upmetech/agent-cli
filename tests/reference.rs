use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

fn candidate() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for name in ["workflow", "kanban", "project"] {
        fs::create_dir_all(root.join(".agents/rules")).unwrap();
        fs::write(root.join(format!(".agents/rules/{name}.md")), name).unwrap();
        if name != "project" {
            let path = root.join(format!(".agents/skills/{name}"));
            fs::create_dir_all(&path).unwrap();
            fs::write(
                path.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: test\n---\nTest"),
            )
            .unwrap();
        }
    }
    for entry in ["AGENTS.md", "CLAUDE.md", "KIMI.md"] {
        fs::write(
            root.join(entry),
            ".agents/rules/workflow.md\n.agents/rules/kanban.md\n.agents/rules/project.md",
        )
        .unwrap();
    }
    fs::write(
        root.join("agent.toml"),
        r#"[workspace]
version="0.1.0"
[engine]
version="0.1.0"
sha256_darwin_arm64="UNRELEASED"
sha256_linux_x86_64="UNRELEASED"
[template]
enabled=false
reason="Reference"
"#,
    )
    .unwrap();
    dir
}
fn check(dir: &Path, release: bool, ok: bool) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-cli"));
    cmd.current_dir(dir).arg("check-reference");
    if release {
        cmd.arg("--release");
    }
    let result = cmd.output().unwrap();
    assert_eq!(
        result.status.code(),
        Some(if ok { 0 } else { 1 }),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}
#[test]
fn candidate_and_release_checks_are_local() {
    let dir = candidate();
    let root = dir.path();
    check(root, false, true);
    check(root, true, false);
    let file = root.join("agent.toml");
    let text = fs::read_to_string(&file)
        .unwrap()
        .replace("UNRELEASED", &"a".repeat(64));
    fs::write(&file, &text).unwrap();
    check(root, true, true);
    for bad in [
        text.replace(&"a".repeat(64), &"A".repeat(64)),
        text.replace("0.1.0", "01.0.0"),
        text.replace("[engine]", "[engine]\nextra=1"),
        text.replace("enabled=false", "enabled=true"),
    ] {
        fs::write(&file, bad).unwrap();
        check(root, true, false);
    }
    assert!(!root.join("tmp").exists());
}
#[test]
fn invalid_reference_files_fail() {
    let dir = candidate();
    let root = dir.path();
    check(root, false, true);
    for path in [
        "AGENTS.md",
        ".agents/rules/project.md",
        ".agents/skills/workflow/SKILL.md",
    ] {
        let file = root.join(path);
        let original = fs::read(&file).unwrap();
        fs::write(
            &file,
            if path.contains("project.md") {
                " "
            } else {
                "broken"
            },
        )
        .unwrap();
        check(root, false, false);
        fs::write(&file, original).unwrap();
    }
    fs::write(root.join(".agents/unknown"), "unexpected").unwrap();
    check(root, false, false);
    fs::remove_file(root.join(".agents/unknown")).unwrap();
    fs::rename(root.join(".agents/rules"), root.join("elsewhere")).unwrap();
    symlink(root.join("elsewhere"), root.join(".agents/rules")).unwrap();
    check(root, false, false);
}
