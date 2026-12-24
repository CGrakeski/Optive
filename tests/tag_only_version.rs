//! Tag-only 模型：通过 Optive 二进制测 new / publish。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]

mod common;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn run_optive(args: &[&str], cwd: &std::path::Path) -> (i32, String, String) {
    let home = cwd.join(".optive_home");
    let index = cwd.join(".optive_index");
    let _ = fs::create_dir_all(&home);
    let _ = fs::create_dir_all(&index);
    common::cli::run_optive_with_index(args, cwd, &home, &index)
}

fn tmp_dir(label: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "optive_{label}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn git(cwd: &std::path::Path, args: &[&str]) {
    let st = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .status()
        .expect("git");
    assert!(st.success(), "git {args:?} failed");
}

fn init_git_repo(root: &std::path::Path) {
    git(root, &["init"]);
    git(root, &["config", "user.email", "test@example.com"]);
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(root, &["config", "tag.gpgsign", "false"]);
    git(root, &["config", "tag.forceSignAnnotated", "false"]);
    let _ = Command::new("git")
        .args(["checkout", "-b", "main"])
        .current_dir(root)
        .status();
}

#[test]
fn new_project_omits_package_version() {
    let parent = tmp_dir("new_no_ver");
    let (code, stdout, stderr) = run_optive(&["new", "DemoPkg"], &parent);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    let toml = fs::read_to_string(parent.join("DemoPkg/Optive.toml")).unwrap();
    assert!(
        !toml.lines().any(|l| l.trim_start().starts_with("version")),
        "{toml}"
    );
    assert!(toml.contains("git tags"), "{toml}");
    let _ = fs::remove_dir_all(&parent);
}

#[test]
fn publish_creates_v_tag_rejects_dirty_and_duplicate() {
    let root = tmp_dir("publish_ok");
    init_git_repo(&root);
    fs::write(
        root.join("Optive.toml"),
        r#"[package]
name = "pubdemo"
entry = "src/main.tive"

[dependencies]
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.tive"), "print(1)\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "init"]);

    let (code, stdout, stderr) = run_optive(&["publish", "0.1.0"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("v0.1.0"), "{stdout}");

    let tags = Command::new("git")
        .args(["tag", "-l"])
        .current_dir(&root)
        .output()
        .unwrap();
    let tags = String::from_utf8_lossy(&tags.stdout);
    assert!(tags.lines().any(|t| t.trim() == "v0.1.0"), "{tags}");

    fs::write(root.join("src/main.tive"), "print(2)\n").unwrap();
    let (code, _, stderr) = run_optive(&["publish", "0.2.0"], &root);
    assert_ne!(code, 0);
    assert!(
        stderr.contains("dirty") || stderr.contains("worktree"),
        "{stderr}"
    );

    git(&root, &["checkout", "--", "."]);
    let (code, _, stderr) = run_optive(&["publish", "0.1.0"], &root);
    assert_ne!(code, 0);
    assert!(stderr.contains("already exists"), "{stderr}");

    let _ = fs::remove_dir_all(&root);
}
