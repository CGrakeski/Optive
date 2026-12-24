#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
//! 验证 `file:///` 本地 Git URL 可作为依赖源（与官方 git 行为一致）。

mod common;

use std::fs;
use std::process::Command;

use common::cli::{git, path_to_file_url, run_optive_with_home, scratch};

#[test]
fn file_url_add_and_run_imports_local_git_dep() {
    let root = scratch("optive_file_git", "playground");
    let home = root.join("optive_home");
    fs::create_dir_all(&home).unwrap();

    // --- 本地「远程」库 greeter ---
    let greeter = root.join("greeter");
    fs::create_dir_all(greeter.join("src")).unwrap();
    fs::write(
        greeter.join("Optive.toml"),
        r#"[package]
name = "greeter"
entry = "src/main.tive"

[dependencies]
"#,
    )
    .unwrap();
    fs::write(
        greeter.join("src/main.tive"),
        r#"export func hi(name) {
    return f"你好，{name}！"
}
export let version = "0.1.0"
"#,
    )
    .unwrap();

    git(&greeter, &["init"]);
    git(&greeter, &["add", "Optive.toml", "src"]);
    git(&greeter, &["commit", "-m", "greeter init"]);

    let file_url = path_to_file_url(&greeter);
    assert!(
        file_url.starts_with("file://"),
        "expected file URL, got {file_url}"
    );

    // --- 应用 hello_app ---
    let app = root.join("hello_app");
    let (code, stdout, stderr) = run_optive_with_home(&["new", "hello_app"], &root, &home);
    assert_eq!(code, 0, "new failed: stderr={stderr}\nstdout={stdout}");
    assert!(app.join("Optive.toml").is_file());

    let (code, stdout, stderr) = run_optive_with_home(&["add", &file_url], &app, &home);
    assert_eq!(
        code, 0,
        "add file:/// failed (git/gix should accept local repos):\nurl={file_url}\nstderr={stderr}\nstdout={stdout}"
    );

    let toml = fs::read_to_string(app.join("Optive.toml")).unwrap();
    assert!(
        toml.contains("greeter") && toml.contains("rev"),
        "toml should pin greeter rev:\n{toml}"
    );

    fs::write(
        app.join("src/main.tive"),
        "import greeter\nprint(greeter.hi(\"小明\"))\nprint(greeter.version)\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive_with_home(&["run"], &app, &home);
    assert_eq!(code, 0, "run failed: stderr={stderr}\nstdout={stdout}");
    assert!(
        stdout.contains("你好，小明") || stdout.contains("小明"),
        "expected greeting, stdout={stdout}"
    );
    assert!(stdout.contains("0.1.0"), "stdout={stdout}");
}

#[test]
fn file_url_clone_into_works() {
    // 更底层：只测 gix clone file:/// → 目录
    let root = scratch("optive_file_git", "clone_only");
    let repo = root.join("lib");
    fs::create_dir_all(&repo).unwrap();
    fs::write(repo.join("README"), "x\n").unwrap();
    git(&repo, &["init"]);
    git(&repo, &["add", "README"]);
    git(&repo, &["commit", "-m", "init"]);

    let url = path_to_file_url(&repo);
    let dest = root.join("cloned");
    // 通过 Optive add 间接覆盖 clone；这里直接调二进制 add 到临时项目更重。
    // 用 `git clone` 对照官方支持：
    let git_clone = Command::new("git")
        .args(["clone", &url, dest.to_str().unwrap()])
        .output()
        .expect("git clone");
    assert!(
        git_clone.status.success(),
        "official git clone file:/// failed: {}\nurl={url}",
        String::from_utf8_lossy(&git_clone.stderr)
    );
    assert!(dest.join("README").is_file());
}
