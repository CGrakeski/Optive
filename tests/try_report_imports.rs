#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]

mod common;

use common::text;
use optive::{run_source, semantic};

fn semantic_messages(source: &str) -> Vec<String> {
    semantic::analyze_source(source)
        .into_iter()
        .map(|(_, _, message)| message)
        .collect()
}

fn run_text(source: &str) -> String {
    run_source(source)
        .unwrap_or_else(|err| panic!("expected run success for {source:?}: {err:?}"))
        .print_string()
}

const SHADOWED_USE_JOIN: &str = r#"import std.text.{ join }
import std.path.{ join }
print(join("-", ["a", "b"]))
"#;

const SHADOWED_USE_JOIN_EXPR: &str = r#"import std.text.{ join }
import std.path.{ join }
join("-", ["a", "b"])
"#;

const DIRECT_PATH_JOIN_EXPR: &str = r#"import std.path.{ join }
join("-", ["a", "b"])
"#;

const DIRECT_PATH_JOIN: &str = r#"import std.path.{ join }
print(join("-", ["a", "b"]))
"#;

#[test]
fn opt05_duplicate_use_binding_is_last_wins_not_duplicate_error() {
    let diagnostics = semantic_messages(SHADOWED_USE_JOIN);
    assert!(
        !diagnostics
            .iter()
            .any(|message| message.contains("duplicate binding")),
        "same-name use imports must not report duplicate binding: {diagnostics:?}"
    );
}

#[test]
fn opt05_duplicate_use_binding_run_matches_path_join() {
    let shadowed = run_text(SHADOWED_USE_JOIN_EXPR);
    let direct = text(DIRECT_PATH_JOIN_EXPR);
    assert_eq!(shadowed, direct);
}

#[test]
fn opt05_duplicate_import_binding_is_last_wins() {
    let source = r#"import std.math as m
import std.path as m
m.join("a", "b")
"#;
    let diagnostics = semantic_messages(source);
    assert!(
        !diagnostics
            .iter()
            .any(|message| message.contains("duplicate binding")),
        "same-name import statements must not report duplicate binding: {diagnostics:?}"
    );
    assert_eq!(run_text(source), "a/b");
}

#[test]
fn opt05_duplicate_use_in_one_list_is_last_wins() {
    let source = r#"import std.math.{ abs, abs }
abs(-3)
"#;
    let diagnostics = semantic_messages(source);
    assert!(
        !diagnostics
            .iter()
            .any(|message| message.contains("duplicate binding")),
        "repeated names in one use list are treated as last-wins: {diagnostics:?}"
    );
    assert_eq!(run_text(source), "3");
}

#[test]
fn opt05_other_duplicate_bindings_still_reported() {
    let let_duplicate = semantic_messages("let value = 1\nlet value = 2\n");
    assert!(
        let_duplicate
            .iter()
            .any(|message| message.contains("duplicate binding `value`")),
        "{let_duplicate:?}"
    );

    let let_then_use = semantic_messages("let join = 1\nimport std.path.{ join }\nprint(join)\n");
    assert!(
        let_then_use
            .iter()
            .any(|message| message.contains("duplicate binding `join`")),
        "a let/use collision is still a duplicate binding: {let_then_use:?}"
    );
}

#[test]
fn opt05_unused_import_still_reported() {
    let diagnostics = semantic_messages("import std.math.{ sin }\nlet x = 1\nprint(x)\n");
    assert!(
        diagnostics
            .iter()
            .any(|message| message.contains("unused import `sin`")),
        "{diagnostics:?}"
    );
}

#[test]
fn opt05_cli_check_and_run_allow_duplicate_use_binding() {
    use std::fs;

    let root =
        std::env::temp_dir().join(format!("optive_try_report_imports_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "try_report_imports"
entry = "src/main.tive"
"#,
    )
    .unwrap();

    fs::write(root.join("src/main.tive"), SHADOWED_USE_JOIN).unwrap();
    let (check_code, check_out, check_err) = common::cli::run_optive(&["check"], &root);
    assert_eq!(
        check_code, 0,
        "check should succeed; stdout={check_out}\nstderr={check_err}"
    );
    assert!(
        !format!("{check_out}{check_err}").contains("duplicate binding"),
        "check must not report duplicate binding: {check_out}{check_err}"
    );
    let (run_code, run_out, run_err) = common::cli::run_optive(&["run"], &root);
    assert_eq!(
        run_code, 0,
        "run should succeed; stdout={run_out}\nstderr={run_err}"
    );
    let shadowed_stdout = run_out.trim().to_string();

    fs::write(root.join("src/main.tive"), DIRECT_PATH_JOIN).unwrap();
    let (direct_code, direct_out, direct_err) = common::cli::run_optive(&["run"], &root);
    let _ = fs::remove_dir_all(&root);
    assert_eq!(
        direct_code, 0,
        "direct run should succeed; stdout={direct_out}\nstderr={direct_err}"
    );
    assert_eq!(shadowed_stdout, direct_out.trim());
}
