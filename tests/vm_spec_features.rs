#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
mod common;

use common::{assert_bool, assert_list, assert_num, assert_text};
use optive::run_source;

#[test]
fn list_comp_simple() {
    assert_list("[x for (x in [1, 2, 3])]", "[1, 2, 3]");
}

#[test]
fn top_level_while_body_const_rebinds_each_iteration() {
    // 顶层循环体没有独立词法帧，第二次迭代不能把 `let` 的初始化
    // 误判成「给 const 赋值」。
    assert_num(
        r"
var i = 0
var sum = 0
while (i < 2) {
let v = i
sum = sum + v
i = i + 1
}
sum
",
        "1",
    );
}

#[test]
fn top_level_loop_body_const_rebinds_each_iteration() {
    assert_num(
        r"
var sum = 0
loop (2) {
let v = 3
sum = sum + v
}
sum
",
        "6",
    );
}

#[test]
fn collections_sorted_min_max_accept_key_callback() {
    // 默认仍是按显示串排序；传入 key 后数字按数值比较。
    assert_list(
        r"
import std.collections.{ sorted }
func ident(n) { return n }
sorted([10, 9, 2, 100, 33], ident)
",
        "[2, 9, 10, 33, 100]",
    );
    assert_list(
        r#"
import std.collections.{ sorted }
sorted([10, 9, 2, 100, 33])
"#,
        "[10, 100, 2, 33, 9]",
    );
    assert_num(
        r"
import std.collections.{ min, max }
func ident(n) { return n }
min([10, 9, 2, 100, 33], ident)
",
        "2",
    );
    assert_num(
        r"
import std.collections.{ max }
func ident(n) { return n }
max([10, 9, 2, 100, 33], ident)
",
        "100",
    );
}

#[test]
fn num_literal_errors_share_one_shape() {
    // 含 `e` / `.` 的字符串曾走另一条解析分支，报成 TypeError: invalid num literal。
    for literal in ["x", "nope", "12x", "a.b"] {
        let source = format!("num.(\"{literal}\")");
        let err = optive::run_source(&source).expect_err("invalid literal must error");
        let msg = err.message().to_string();
        assert!(
            msg.contains(&format!("invalid number literal: {literal}")),
            "unexpected message for {literal}: {msg}"
        );
    }
}

#[test]
fn list_comp_with_guard() {
    assert_list("[x * x for (x in [1, 2, 3]) if (x > 1)]", "[4, 9]");
}

#[test]
fn std_decos_log_decorator() {
    assert_num(
        r"
import std.decos.{ log }
var calls = 0
log func f(x) {
    calls = calls + 1
    return x * 2
}
f(3)
calls
",
        "1",
    );
}

#[test]
fn std_decos_memoize_caches_calls() {
    assert_num(
        r"
import std.decos.{ memoize }
var calls = 0
memoize func f(x) {
    calls = calls + 1
    return x * 2
}
f(3)
f(3)
calls
",
        "1",
    );
}

#[test]
fn std_decos_memoize_has_a_bounded_cache() {
    assert_num(
        r"
import std.decos.{ memoize }
var calls = 0
memoize func f(x) {
    calls = calls + 1
    return x
}
var i = 0
loop (1025) {
    f(i)
    i = i + 1
}
f(0)
calls
",
        "1026",
    );
}

#[test]
fn std_decos_once_runs_once() {
    assert_num(
        r"
import std.decos.{ once }
var calls = 0
once func f() {
    calls = calls + 1
    return 42
}
f()
f()
calls
",
        "1",
    );
}

#[test]
fn type_convert_text_handler() {
    assert_text(
        r"
text.__convert__.__dispatch__.append(do(t, v) { return str(v + 1) })
text.(41)
",
        "42",
    );
}

#[test]
fn type_convert_bool_default_handler() {
    assert_bool(
        r"
bool.(1)
",
        true,
    );
}

#[test]
fn type_convert_struct_handler() {
    assert_num(
        r"
struct A { let n }
A.__convert__.__dispatch__.append(do(t, v) { return A(v) })
A.(7).n
",
        "7",
    );
}

#[test]
fn type_convert_list_iterator_roundtrip() {
    assert_list(
        r"
import std.math.{ range }
list.(range(3))
",
        "[0, 1, 2]",
    );
    assert_text(
        r"
let xs = [10, 20]
type(iterator.(xs))
",
        "iterator",
    );
}

#[test]
fn ctor_and_convert_errors_are_distinct() {
    for (src, needle) in [
        ("iterator(1)", "cannot construct iterator from num"),
        ("iterator([1, 2])", "cannot construct iterator from list"),
        ("iterator()", "is not constructed with ()"),
        ("iterator.(1)", "cannot convert num to iterator"),
        ("iterator.()", "cannot convert nonetype to iterator"),
        (r#"num("a")"#, "cannot construct num from text"),
        (r#"num.("a")"#, "invalid number literal: a"),
        ("text(42)", "cannot construct text from num"),
        ("bool(1)", "cannot construct bool from num"),
        ("bytes([65, 66])", "cannot construct bytes from list"),
        ("list(1)", "cannot construct list from num"),
    ] {
        let err = run_source(src).unwrap_err().to_string();
        assert!(err.contains(needle), "source: {src}, got: {err}");
        assert!(
            !err.contains("TypeError: TypeError"),
            "doubled TypeError in {src}: {err}"
        );
    }
    assert_eq!(run_source(r#"num.("42")"#).unwrap().display_string(), "42");
    assert_eq!(run_source("num(42)").unwrap().display_string(), "42");
    assert_eq!(run_source("text.(42)").unwrap().display_string(), "\"42\"");
    assert_eq!(
        run_source(r#"text("hi")"#).unwrap().display_string(),
        "\"hi\""
    );
    assert_eq!(run_source("bool.(1)").unwrap().display_string(), "true");
    assert_eq!(
        run_source("bytes.([65, 66]).decode()")
            .unwrap()
            .display_string(),
        "\"AB\""
    );
    assert_eq!(
        run_source("list.(iterator.([10, 20]))")
            .unwrap()
            .display_string(),
        "[10, 20]"
    );
}
