#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
//! std.macros 实用宏库冒烟测试。
mod common;

use common::{assert_num, run_err, value};
use optive::value::Value;

#[test]
fn macros_assert_eq_ok() {
    let _ = value(
        r"
import std.macros.{ assert_eq }
assert_eq{1 + 1, 2}
0
",
    );
}

#[test]
fn macros_assert_eq_fails() {
    run_err(
        r"
import std.macros.{ assert_eq }
assert_eq{1, 2}
",
    );
}

#[test]
fn macros_dbg_returns_value() {
    assert_num(
        r"
import std.macros.{ dbg }
dbg{6 * 7}
",
        "42",
    );
}

#[test]
fn macros_or_else() {
    assert_num(
        r"
import std.macros.{ or_else }
or_else{none, 9}
",
        "9",
    );
}

#[test]
fn macros_todo_throws() {
    run_err(
        r"
import std.macros.{ todo }
todo{}
",
    );
}

#[test]
fn macros_when_unless() {
    assert_num(
        r"
import std.macros.{ when, unless }
when{true, 7}
",
        "7",
    );
    assert_num(
        r"
import std.macros.{ unless }
unless{false, 11}
",
        "11",
    );
}

#[test]
fn macros_identity_and_stringify() {
    assert_num(
        r"
import std.macros.{ identity }
identity{3 + 4}
",
        "7",
    );
    match value(
        r"
import std.macros.{ stringify }
stringify{1 + 2}
",
    ) {
        // §12：stringify 返回 std.tokens.unparse 的未求值文本。
        Value::Text(s) => assert_eq!(s, "1 + 2"),
        other => panic!("{}", other.display_string()),
    }
}
