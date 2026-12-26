#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
//! 字符串 import 分类必须由运行时与构建器共享，避免 `run` / `build` 选到不同模块。

mod common;

use std::fs;

use common::cli::{run_optive, scratch};
use optive::compiler::module_resolve::{StringModuleSpec, classify_string_module};

fn parts(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

#[test]
fn string_import_spec_classification_is_shared() {
    assert_eq!(
        classify_string_module("greeter"),
        StringModuleSpec::Package(parts(&["greeter"]))
    );
    assert_eq!(
        classify_string_module("example-proj.src.lib"),
        StringModuleSpec::Package(parts(&["example-proj", "src", "lib"]))
    );
    assert_eq!(
        classify_string_module("  example-proj.sub  "),
        StringModuleSpec::Package(parts(&["example-proj", "sub"]))
    );
    for file in [
        "./helper.tive",
        "../helper.tive",
        "src/helper.tive",
        "src\\helper.tive",
        "helper.tive",
        "src/helper",
        "",
        "   ",
    ] {
        assert_eq!(
            classify_string_module(file),
            StringModuleSpec::File,
            "expected file spec for {file:?}"
        );
    }
}

fn nested_import_project(name: &str, nested_source: &str) -> std::path::PathBuf {
    let root = scratch("optive_import_consistency", name);
    fs::create_dir_all(root.join("src/sub")).unwrap();
    fs::write(
        root.join("Optive.toml"),
        format!("[package]\nname = \"{name}\"\nentry = \"src/main.tive\"\n"),
    )
    .unwrap();
    fs::write(root.join("src/helper.tive"), "export let n = 21\n").unwrap();
    fs::write(root.join("src/sub/mod.tive"), nested_source).unwrap();
    root
}

#[test]
fn bare_string_import_from_nested_module_resolves_like_runtime() {
    let root = nested_import_project(
        "bare_nested",
        "import \"helper\"\nexport let value = helper.n * 2\n",
    );
    fs::write(
        root.join("src/main.tive"),
        "import \"sub/mod.tive\" as nested\nprint(nested.value)\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["run"], &root);
    assert_eq!(code, 0, "run failed: stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("42"), "stdout={stdout}");

    let (code, stdout, stderr) = run_optive(&["build"], &root);
    assert_eq!(code, 0, "build failed: stderr={stderr}\nstdout={stdout}");
}

#[test]
fn use_file_path_package_spec_from_nested_module_resolves_like_runtime() {
    let root = nested_import_project(
        "use_nested",
        "import \"helper\".{ n }\nexport let value = n * 2\n",
    );
    fs::write(
        root.join("src/main.tive"),
        "import \"sub/mod.tive\" as nested\nprint(nested.value)\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["run"], &root);
    assert_eq!(code, 0, "run failed: stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("42"), "stdout={stdout}");

    let (code, stdout, stderr) = run_optive(&["build"], &root);
    assert_eq!(code, 0, "build failed: stderr={stderr}\nstdout={stdout}");
}
