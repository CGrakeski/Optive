#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
//! `pack_name = "0.1.2"` 从 index.json 查 git URL，再按版本 tag 安装。

mod common;

use std::fs;

use common::cli::{git, path_to_file_url, run_optive_with_index, scratch};

#[test]
fn index_version_string_clones_tagged_pack() {
    let root = scratch("optive_index_pack", "vstr");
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
        r#"export func hi(name) {
    return f"你好，{name}！"
}
export let version = "0.1.2"
"#,
    )
    .unwrap();
    git(&greeter, &["init"]);
    git(&greeter, &["add", "Optive.toml", "src"]);
    git(&greeter, &["commit", "-m", "greeter 0.1.2"]);
    git(&greeter, &["tag", "0.1.2"]);

    let file_url = path_to_file_url(&greeter);
    fs::write(
        index_dir.join("index.json"),
        format!(r#"{{"greeter":"{file_url}"}}"#),
    )
    .unwrap();

    let app = root.join("hello_app");
    let (code, stdout, stderr) =
        run_optive_with_index(&["new", "hello_app"], &root, &home, &index_dir);
    assert_eq!(code, 0, "new failed: stderr={stderr}\nstdout={stdout}");

    let toml_path = app.join("Optive.toml");
    let mut toml = fs::read_to_string(&toml_path).unwrap();
    toml.push_str("greeter = \"0.1.2\"\n");
    fs::write(&toml_path, toml).unwrap();
    fs::write(
        app.join("src/main.tive"),
        "import greeter\nprint(greeter.hi(\"小明\"))\nprint(greeter.version)\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive_with_index(&["run"], &app, &home, &index_dir);
    assert_eq!(code, 0, "run failed: stderr={stderr}\nstdout={stdout}");
    assert!(
        stdout.contains("你好，小明") || stdout.contains("小明"),
        "expected greeting, stdout={stdout}"
    );
    assert!(stdout.contains("0.1.2"), "stdout={stdout}");

    let lock = fs::read_to_string(app.join("Optive.lock")).unwrap();
    assert!(
        lock.contains("tag") && lock.contains("0.1.2"),
        "lock should record version tag:\n{lock}"
    );
}

#[test]
fn index_caret_range_picks_highest_matching_tag() {
    let root = scratch("optive_index_pack", "caret");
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
        "export let version = \"0.1.0\"\n",
    )
    .unwrap();
    git(&greeter, &["init"]);
    git(&greeter, &["add", "Optive.toml", "src"]);
    git(&greeter, &["commit", "-m", "0.1.0"]);
    git(&greeter, &["tag", "0.1.0"]);

    fs::write(
        greeter.join("src/main.tive"),
        "export let version = \"0.1.2\"\n",
    )
    .unwrap();
    git(&greeter, &["add", "src"]);
    git(&greeter, &["commit", "-m", "0.1.2"]);
    git(&greeter, &["tag", "0.1.2"]);

    fs::write(
        greeter.join("src/main.tive"),
        "export let version = \"0.2.0\"\n",
    )
    .unwrap();
    git(&greeter, &["add", "src"]);
    git(&greeter, &["commit", "-m", "0.2.0"]);
    git(&greeter, &["tag", "0.2.0"]);

    let file_url = path_to_file_url(&greeter);
    fs::write(
        index_dir.join("index.json"),
        format!(r#"{{"greeter":"{file_url}"}}"#),
    )
    .unwrap();

    let app = root.join("hello_app");
    let (code, stdout, stderr) =
        run_optive_with_index(&["new", "hello_app"], &root, &home, &index_dir);
    assert_eq!(code, 0, "new failed: stderr={stderr}\nstdout={stdout}");

    let toml_path = app.join("Optive.toml");
    let mut toml = fs::read_to_string(&toml_path).unwrap();
    toml.push_str("greeter = \"^0.1.0\"\n");
    fs::write(&toml_path, toml).unwrap();
    fs::write(
        app.join("src/main.tive"),
        "import greeter\nprint(greeter.version)\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive_with_index(&["run"], &app, &home, &index_dir);
    assert_eq!(code, 0, "run failed: stderr={stderr}\nstdout={stdout}");
    assert!(
        stdout.contains("0.1.2"),
        "caret should pick 0.1.2 not 0.2.0, stdout={stdout}"
    );
    assert!(
        !stdout.contains("0.2.0"),
        "must not select 0.2.0 for ^0.1.0, stdout={stdout}"
    );
}
