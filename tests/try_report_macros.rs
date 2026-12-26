//! OPT-01 / OPT-08 回归测试。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use optive::value::Value;
use std::sync::{Arc, Mutex};

fn run_capture(source: &str) -> (Value, String) {
    let buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let buf2 = buf.clone();
    let sink = optive::vm::OutputSink::new(move |_stream, text| {
        buf2.lock().unwrap().extend_from_slice(text.as_bytes());
    });
    let mut vm = optive::vm::Vm::new();
    vm.set_output_sink(sink);
    let value = optive::run_source_in_vm(&mut vm, source, "<test>").unwrap();
    let out = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
    (value, out)
}

fn assert_time_line(out: &str) {
    let line = out
        .lines()
        .find(|line| line.starts_with("[time_it] "))
        .unwrap_or_else(|| panic!("missing [time_it] timing line in output: {out:?}"));
    assert!(line.ends_with(" s"), "unexpected timing line: {line:?}");
}

#[test]
fn time_it_expression_returns_value() {
    let (value, out) = run_capture(
        r#"
import std.macros.{ time_it }
print(time_it{ 40 + 2 })
"#,
    );
    assert!(matches!(value, Value::None));
    assert_time_line(&out);
    assert!(out.lines().any(|line| line == "42"), "output: {out:?}");

    let (value, out) = run_capture(
        r#"
import std.macros.{ time_it }
time_it{ 40 + 2 }
"#,
    );
    assert_time_line(&out);
    match value {
        Value::Num(n) => assert_eq!(n.to_string(), "42"),
        other => panic!("expected num 42, got {}", other.display_string()),
    }
}

#[test]
fn time_it_call_expression_returns_value() {
    let (_, out) = run_capture(
        r#"
import std.macros.{ time_it }
func f() {
    return 7
}
print(time_it{ f() })
"#,
    );
    assert_time_line(&out);
    assert!(out.lines().any(|line| line == "7"), "output: {out:?}");
}

#[test]
fn time_it_statement_block_runs() {
    let (value, out) = run_capture(
        r#"
import std.macros.{ time_it }
time_it{ print("hi") }
"#,
    );
    assert!(matches!(value, Value::None));
    assert_time_line(&out);
    assert!(out.lines().any(|line| line == "hi"), "output: {out:?}");
}

#[test]
fn time_it_function_expression_returns_function() {
    let (_, out) = run_capture(
        r#"
import std.macros.{ time_it }
let x = time_it{ do() { 40 + 2 } }
print(x())
"#,
    );
    assert_time_line(&out);
    assert!(out.lines().any(|line| line == "42"), "output: {out:?}");
}

#[test]
fn time_it_empty_input_returns_none() {
    let (_, out) = run_capture(
        r#"
import std.macros.{ time_it }
let r = time_it{}
print(r)
"#,
    );
    assert_time_line(&out);
    assert!(out.lines().any(|line| line == "none"), "output: {out:?}");
}

#[test]
fn time_it_multi_statement_block_returns_last_value() {
    let (_, out) = run_capture(
        r#"
import std.macros.{ time_it }
print(time_it{
    let a = 1
    a + 41
})
"#,
    );
    assert_time_line(&out);
    assert!(out.lines().any(|line| line == "42"), "output: {out:?}");
}

#[test]
fn opt08_parser_brace_assignment_is_statement_block() {
    let (_, out) = run_capture(
        r#"
var flag = 0
{ flag = 123 }
print(flag)
"#,
    );
    assert_eq!(out, "123\n");
}

#[test]
fn opt08_bound_statement_block_writes_outer_scope_under_if() {
    let (_, out) = run_capture(
        r#"
macro run(tokens) {
    let body = std.tokens.parse(tokens)
    quote with(b) { if (true) b }.bind(b = body)
}
var flag = 0
run{ flag = 123 }
print(flag)
"#,
    );
    assert_eq!(out, "123\n");
}

#[test]
fn opt08_bound_statement_block_in_bare_block_and_if_block() {
    let (_, out) = run_capture(
        r#"
macro run_bare(tokens) {
    let body = std.tokens.parse(tokens)
    quote with(b) { b }.bind(b = body)
}
macro run_if_block(tokens) {
    let body = std.tokens.parse(tokens)
    quote with(b) { if (true) { b } }.bind(b = body)
}
var flag = 0
run_bare{ flag = 123 }
print(flag)
flag = 0
run_if_block{ flag = 123 }
print(flag)
"#,
    );
    assert_eq!(out, "123\n123\n");
}

#[test]
fn opt08_bound_multi_statement_block_writes_outer_scope() {
    let (_, out) = run_capture(
        r#"
macro run(tokens) {
    let body = std.tokens.parse(tokens)
    quote with(b) { if (true) b }.bind(b = body)
}
var flag = 0
run{
    flag = 123
    flag = flag + 1
}
print(flag)
"#,
    );
    assert_eq!(out, "124\n");
}

#[test]
fn opt08_bound_block_with_hygienic_local_still_writes_outer_scope() {
    let (_, out) = run_capture(
        r#"
macro run_local(tokens) {
    let body = std.tokens.parse(tokens)
    quote(h) with(b) {
        {
            let h = 5
            b
        }
    }.bind(b = body)
}
let h = 99
var flag = 0
run_local{ flag = 123 }
print(flag)
print(h)
"#,
    );
    assert_eq!(out, "123\n99\n");
}
