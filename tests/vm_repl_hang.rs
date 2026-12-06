#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
mod common;

use optive::{run_source_in_vm, vm::Vm};

#[test]
fn repl_undefined_name_in_callee_should_error() {
    let mut vm = Vm::new();
    run_source_in_vm(&mut vm, "func a() { b() }", "<repl>").expect("define a");
    run_source_in_vm(&mut vm, "func b() { c }", "<repl>").expect("define b");
    let err = run_source_in_vm(&mut vm, "a()", "<repl>").expect_err("should error");
    let msg = err.to_string();
    assert!(
        msg.contains("undefined name") || msg.contains('c'),
        "unexpected error: {msg}"
    );
}

#[test]
fn error_stack_caller_frame_points_at_call_site() {
    // line_map 紧化曾把行号整体错开一位，导致调用者帧指向前一条语句。
    let src = "func b() { return int(num.(\"nope\")) }\nprint(\"a\")\nprint(b())\n";
    let mut vm = Vm::new();
    let err = run_source_in_vm(&mut vm, src, "<repl>").expect_err("should error");
    let msg = err.to_string();
    assert!(
        msg.contains("line 3, in <module>"),
        "caller frame line is wrong: {msg}"
    );
    assert!(msg.contains("print(b())"), "missing call-site source: {msg}");
    assert!(msg.contains("in b"), "missing callee frame: {msg}");
}

#[test]
fn awaiting_failed_task_keeps_task_frames() {
    let src = "func task() {\nlet line = 1\nreturn int(num.(\"nope\"))\n}\n\
               let h = go task()\nprint(await h)\n";
    let mut vm = Vm::new();
    let err = run_source_in_vm(&mut vm, src, "<repl>").expect_err("should error");
    let msg = err.to_string();
    assert!(msg.contains("line 3, in task"), "missing task frame: {msg}");
    assert!(
        msg.contains("return int(num."),
        "missing failing statement: {msg}"
    );
    assert!(
        msg.contains("in <module>"),
        "missing awaiting frame: {msg}"
    );
}

#[test]
fn repl_error_shows_call_stack_and_context() {
    let mut vm = Vm::new();
    run_source_in_vm(&mut vm, "func a() { b() }", "<repl>").expect("define a");
    run_source_in_vm(&mut vm, "func b() { c }", "<repl>").expect("define b");
    let err = run_source_in_vm(&mut vm, "a()", "<repl>").expect_err("should error");
    let msg = err.to_string();
    assert!(msg.contains("Traceback"), "missing traceback:\n{msg}");
    assert!(msg.contains("in a"), "missing frame a:\n{msg}");
    assert!(msg.contains("in b"), "missing frame b:\n{msg}");
    assert!(msg.contains("b()"), "missing call site context:\n{msg}");
    assert!(
        msg.contains("undefined name: c"),
        "missing error message:\n{msg}"
    );
    let lines: Vec<&str> = msg.lines().collect();
    let caret = lines.iter().rev().find(|l| l.contains('^')).unwrap();
    let src = lines.iter().rev().find(|l| l.contains("func b()")).unwrap();
    // `c` in `func b() { c }` is column 12 (1-based); traceback indents with 4 spaces.
    const C_COLUMN: usize = 12;
    assert_eq!(
        caret.find('^'),
        Some(4 + (C_COLUMN - 1)),
        "caret should point at c (column {C_COLUMN}):\n{msg}"
    );
    assert_eq!(
        src.chars().nth(4 + (C_COLUMN - 1)),
        Some('c'),
        "expected source column {C_COLUMN} to be 'c':\n{msg}"
    );
}

#[test]
fn repl_assignment_does_not_echo_stale_stack() {
    let mut vm = Vm::new();
    let v = run_source_in_vm(&mut vm, "1", "<repl>").unwrap();
    assert_eq!(v.display_string(), "1");
    let v = run_source_in_vm(&mut vm, "a = 1", "<repl>").unwrap();
    assert!(
        matches!(v, optive::value::Value::None),
        "assignment should not echo prior stack top, got {}",
        v.display_string()
    );
    let v = run_source_in_vm(&mut vm, "a = 2", "<repl>").unwrap();
    assert!(
        matches!(v, optive::value::Value::None),
        "assignment should yield none, got {}",
        v.display_string()
    );
    let v = run_source_in_vm(&mut vm, "a", "<repl>").unwrap();
    assert_eq!(v.display_string(), "2");
}
