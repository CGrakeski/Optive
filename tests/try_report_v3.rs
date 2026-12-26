#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! RETEST_REPORT_V3 回归：递归生成器、嵌套生成器消费与 use 诊断。
mod common;

use common::{assert_num, assert_text, value};

#[test]
fn recursive_generator_with_yield_from() {
    let v = value(
        r"
func walk(n) {
    if (n > 0) {
        yield from walk(n - 1)
    }
    yield n
}
list.(walk(2))
",
    );
    assert_eq!(v.display_string(), "[0, 1, 2]");
}

#[test]
fn recursive_generator_with_for_yield() {
    let v = value(
        r"
func walk(n) {
    if (n > 0) {
        for (x in walk(n - 1)) { yield x }
    }
    yield n
}
list.(walk(2))
",
    );
    assert_eq!(v.display_string(), "[0, 1, 2]");
}

#[test]
fn recursive_generator_call_returns_iterator() {
    let v = value(
        r#"
func f(n) {
    yield n
    if (n > 0) {
        let t = f(n - 1)
        yield type(t)
        yield next(t)
    }
}
list.(f(1))
"#,
    );
    assert_eq!(v.display_string(), "[1, iterator, 0]");
}

#[test]
fn generator_consuming_another_generator_with_for() {
    let v = value(
        r"
func inner() {
    yield 1
    yield 2
}
func outer() {
    for (x in inner()) { yield x }
}
list.(outer())
",
    );
    assert_eq!(v.display_string(), "[1, 2]");
}

#[test]
fn generator_consuming_another_generator_with_next() {
    let v = value(
        r"
func inner() {
    yield 1
    yield 2
}
func outer() {
    let g = inner()
    var i = 0
    while (i < 2) {
        yield next(g)
        i = i + 1
    }
}
list.(outer())
",
    );
    assert_eq!(v.display_string(), "[1, 2]");
}

#[test]
fn do_generator_function_and_iife() {
    assert_text(
        r"
let factory = do() {
    yield 1
    yield 2
}
str(list.(factory()))
",
        "[1, 2]",
    );
    assert_text(
        r"
str(list.(do {
    yield 1
    yield 2
}))
",
        "[1, 2]",
    );
}

#[test]
fn old_use_syntax_has_migration_diagnostic() {
    let err = optive::parse_program("use std.math.{ range }").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("`use`"), "{msg}");
    assert!(msg.contains("import"), "{msg}");
    // use 仍是普通标识符，用作变量/调用不应被诊断拦截。
    assert_num("var use = 1\nuse + 1", "2");
}
