#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{assert_bool, assert_num, assert_text};
use optive::run_source;

#[test]
fn uninstalled_global_names_are_not_folded() {
    for call in ["min(1, 2)", "max(1, 2)", "abs(-1)", "range(3)"] {
        let source = format!("print({call})");
        assert!(
            optive::compile(&source).is_ok(),
            "{call} must remain a runtime lookup, not a compile error"
        );
        let error = run_source(&source).expect_err("undefined global must fail at runtime");
        let text = error.to_string();
        assert!(
            text.contains("NameError") || text.contains("undefined name"),
            "{call}: {text}"
        );
        assert!(
            optive::compile(&format!("const X = {call}\n")).is_err(),
            "{call} must not fold into a const value"
        );
        assert!(
            optive::compile(&format!("const func f() {{ return {call} }}\n1\n")).is_err(),
            "{call} must not be treated as a pure const builtin"
        );
    }
    // `tuple` resolves through the runtime type registry, not a global
    // builtin; it must not be constant-folded as a pure builtin either.
    assert!(
        optive::compile("const X = tuple(1, 2)\n").is_err(),
        "tuple must not fold into a const value"
    );
}

#[test]
fn constant_folding_respects_user_binding_shadowing() {
    assert_num(
        r"
func len(x) { return 99 }
len([1, 2, 3])
",
        "99",
    );
    assert_num(
        r"
const func len(x) { return 99 }
const X = len([1, 2, 3])
X
",
        "99",
    );
    assert_num(
        r"
let len = do (x) { return 12 }
len([1, 2, 3])
",
        "12",
    );
}

#[test]
fn constant_folding_respects_local_shadowing() {
    assert_num(
        r"
func first(x) { return 7 }
func call_len(len) { return len([1, 2, 3]) }
call_len(first)
",
        "7",
    );
    assert_num(
        r"
func first(x) { return 8 }
func call_len() {
    let len = first
    return len([1, 2, 3])
}
call_len()
",
        "8",
    );
    assert!(
        optive::compile(
            r"
const func call_len(len) { return len([1, 2, 3]) }
const X = call_len(1)
"
        )
        .is_err(),
        "const function parameter must shadow the builtin"
    );
    assert!(
        optive::compile(
            r"
const func call_len() {
    let len = 1
    return len([1, 2, 3])
}
const X = call_len()
"
        )
        .is_err(),
        "const function local must shadow the builtin"
    );
}

#[test]
fn unrelated_local_shadowing_does_not_block_const_builtin_folding() {
    assert_num(
        r"
func helper(len) { return len }
const X = len([1, 2, 3])
X
",
        "3",
    );
    assert_num(
        r"
func helper(len) { return len }
const func size() { return len((1, 2, 3)) }
const X = size()
X
",
        "3",
    );
}

#[test]
fn int_text_semantics_match_between_const_and_runtime() {
    assert_num("const X = int(\"42\")\nX", "42");
    assert_num("let s = \"42\"\nint(s)", "42");
    assert_num("const X = int(\" -42 \")\nX", "-42");
    assert_num("let s = \" -42 \"\nint(s)", "-42");
    assert_text(
        "const X = str(int(\"123456789012345678901234567890\"))\nX",
        "123456789012345678901234567890",
    );
    assert_text(
        "let s = \"123456789012345678901234567890\"\nstr(int(s))",
        "123456789012345678901234567890",
    );
    for expr in [r#"int("1.5")"#, r#"int("1/2")"#] {
        let runtime = run_source(expr).expect_err("runtime int rejects non-decimal text");
        assert!(
            runtime.to_string().contains("invalid number text"),
            "{runtime}"
        );
        let const_err = optive::compile(&format!("const X = {expr}\n"))
            .err()
            .expect("const int rejects non-decimal text");
        assert!(
            const_err.to_string().contains("invalid number text"),
            "{const_err}"
        );
    }
    assert_num("const X = int(3 / 2)\nX", "1");
    assert_num("let n = 3 / 2\nint(n)", "1");
    assert_num("const X = int(-3 / 2)\nX", "-1");
    assert_num("let n = -3 / 2\nint(n)", "-1");
    assert_num("const X = int(true)\nX", "1");
    assert_num("let b = true\nint(b)", "1");
    assert_num("const X = int(1.5)\nX", "1");
    assert_num("let n = 1.5\nint(n)", "1");
}

#[test]
fn text_ordering_matches_between_const_and_runtime() {
    for (left, right, op, expected) in [
        ("\"a\"", "\"b\"", "<", true),
        ("\"b\"", "\"a\"", "<", false),
        ("\"a\"", "\"a\"", "<", false),
        ("\"a\"", "\"b\"", "<=", true),
        ("\"a\"", "\"a\"", "<=", true),
        ("\"b\"", "\"a\"", "<=", false),
        ("\"b\"", "\"a\"", ">", true),
        ("\"a\"", "\"b\"", ">", false),
        ("\"a\"", "\"a\"", ">=", true),
        ("\"a\"", "\"b\"", ">=", false),
        ("\"apple\"", "\"apples\"", "<", true),
        ("\"é\"", "\"z\"", ">", true),
    ] {
        assert_bool(&format!("const X = {left} {op} {right}\nX"), expected);
        assert_bool(
            &format!("let a = {left}\nlet b = {right}\na {op} b"),
            expected,
        );
    }
    assert!(optive::compile("const X = \"a\" < 1\n").is_err());
    assert!(run_source("\"a\" < 1").is_err());
}

#[test]
fn bytes_membership_matches_between_const_and_runtime() {
    let cases = [
        (
            r#"b"ab" in b"xaby""#,
            "let needle = b\"ab\"\nlet haystack = b\"xaby\"\nneedle in haystack",
            true,
        ),
        (
            r#"b"ba" in b"xaby""#,
            "let needle = b\"ba\"\nlet haystack = b\"xaby\"\nneedle in haystack",
            false,
        ),
        (
            r#"b"" in b"xaby""#,
            "let needle = b\"\"\nlet haystack = b\"xaby\"\nneedle in haystack",
            true,
        ),
        (
            r#"97 in b"abc""#,
            "let needle = 97\nlet haystack = b\"abc\"\nneedle in haystack",
            true,
        ),
        (
            r#"100 in b"abc""#,
            "let needle = 100\nlet haystack = b\"abc\"\nneedle in haystack",
            false,
        ),
        (
            r#"256 in b"abc""#,
            "let needle = 256\nlet haystack = b\"abc\"\nneedle in haystack",
            false,
        ),
        (
            r#"1 in b"abc""#,
            "let needle = 1\nlet haystack = b\"abc\"\nneedle in haystack",
            false,
        ),
    ];
    for (const_expr, runtime_source, expected) in cases {
        assert_bool(&format!("const X = {const_expr}\nX"), expected);
        assert_bool(runtime_source, expected);
    }
    assert!(
        optive::compile("const X = 1 in 1\n").is_err(),
        "non-container membership must remain non-constant"
    );
}
