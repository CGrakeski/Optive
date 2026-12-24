#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
//! `Optive add pack@version` / `Optive search` 集成测试。

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::cli::{git, path_to_file_url, run_optive_with_index, scratch};

fn setup_greeter_index(root: &Path) -> (PathBuf, PathBuf, String) {
    let home = root.join("optive_home");
    let index_dir = root.join("index");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&index_dir).unwrap();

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
        "export let version = \"0.1.2\"\n",
    )
    .unwrap();
    git(&greeter, &["init"]);
    git(&greeter, &["add", "Optive.toml", "src"]);
    git(&greeter, &["commit", "-m", "greeter 0.1.2"]);
    git(&greeter, &["tag", "0.1.2"]);

    let file_url = path_to_file_url(&greeter);
    fs::write(
        index_dir.join("index.json"),
        format!(r#"{{"greeter":"{file_url}","otherpack":"https://example.com/other.git"}}"#),
    )
    .unwrap();
    (home, index_dir, file_url)
}

#[test]
fn search_filters_by_substring() {
    let root = scratch("optive_add_search", "search");
    let (home, index_dir, _) = setup_greeter_index(&root);

    let (code, stdout, stderr) =
        run_optive_with_index(&["search", "Greet"], &root, &home, &index_dir);
    assert_eq!(code, 0, "search failed: stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("greeter"), "stdout={stdout}");
    assert!(!stdout.contains("otherpack"), "stdout={stdout}");

    let (code, stdout, stderr) = run_optive_with_index(&["search"], &root, &home, &index_dir);
    assert_eq!(
        code, 0,
        "search all failed: stderr={stderr}\nstdout={stdout}"
    );
    assert!(
        stdout.contains("greeter") && stdout.contains("otherpack"),
        "stdout={stdout}"
    );
}

#[test]
fn add_pack_at_version_writes_index_dep() {
    let root = scratch("optive_add_search", "add_ver");
    let (home, index_dir, _) = setup_greeter_index(&root);

    let app = root.join("hello_app");
    let (code, stdout, stderr) =
        run_optive_with_index(&["new", "hello_app"], &root, &home, &index_dir);
    assert_eq!(code, 0, "new failed: stderr={stderr}\nstdout={stdout}");

    let (code, stdout, stderr) =
        run_optive_with_index(&["add", "greeter@0.1.2"], &app, &home, &index_dir);
    assert_eq!(code, 0, "add failed: stderr={stderr}\nstdout={stdout}");
    assert!(
        stdout.contains("added greeter") || stderr.contains("added greeter"),
        "expected status line, stdout={stdout} stderr={stderr}"
    );

    let toml = fs::read_to_string(app.join("Optive.toml")).unwrap();
    assert!(
        toml.contains("greeter") && toml.contains("0.1.2"),
        "toml should have index dep:\n{toml}"
    );
    assert!(
        !toml.contains("git ="),
        "index add should not write git table:\n{toml}"
    );

    let lock = fs::read_to_string(app.join("Optive.lock")).unwrap();
    assert!(
        lock.contains("0.1.2") || lock.contains("tag"),
        "lock should record resolved tag:\n{lock}"
    );
}

#[test]
fn add_pack_without_version_picks_latest_tag() {
    let root = scratch("optive_add_search", "add_latest");
    let (home, index_dir, _) = setup_greeter_index(&root);
    let greeter = root.join("greeter");
    git(&greeter, &["tag", "0.1.0"]);
    fs::write(
        greeter.join("src/main.tive"),
        "export let version = \"0.2.0\"\n",
    )
    .unwrap();
    git(&greeter, &["add", "src"]);
    git(&greeter, &["commit", "-m", "greeter 0.2.0"]);
    git(&greeter, &["tag", "0.2.0"]);

    let app = root.join("hello_app");
    let (code, stdout, stderr) =
        run_optive_with_index(&["new", "hello_app"], &root, &home, &index_dir);
    assert_eq!(code, 0, "new failed: stderr={stderr}\nstdout={stdout}");

    let (code, stdout, stderr) =
        run_optive_with_index(&["add", "greeter"], &app, &home, &index_dir);
    assert_eq!(code, 0, "add failed: stderr={stderr}\nstdout={stdout}");

    let toml = fs::read_to_string(app.join("Optive.toml")).unwrap();
    assert!(
        toml.contains("greeter") && toml.contains("0.2.0"),
        "expected exact latest 0.2.0:\n{toml}"
    );
    let lock = fs::read_to_string(app.join("Optive.lock")).unwrap();
    assert!(
        lock.contains("0.2.0"),
        "lock should record newest tag:\n{lock}"
    );
}
