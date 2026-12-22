#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;
use common::{assert_bool, assert_num};
use optive::run_source;

fn assert_eval_matches(prefix: &str, expression: &str) {
    let ordinary = run_source(&format!("{prefix}\n{expression}")).unwrap();
    let evaluated = run_source(&format!("{prefix}\neval(std.ast.parse({expression:?}))")).unwrap();
    assert_eq!(
        ordinary.display_string(),
        evaluated.display_string(),
        "{expression}"
    );
    let roundtrip = run_source(&format!(
        "{prefix}\neval(std.ast.parse(std.ast.unparse(std.ast.parse({expression:?}))))"
    ))
    .unwrap();
    assert_eq!(
        ordinary.display_string(),
        roundtrip.display_string(),
        "roundtrip: {expression}"
    );
}

#[test]
fn eval_uses_the_full_expression_language() {
    for expression in [
        "1 + 2 * 3",
        "100 * (100 - 1) / 2",
        "(1 + 2) * 3",
        "10 - (3 - 1)",
        "16 / (4 / 2)",
        "(2 ** 3) ** 2",
        "2 ** (3 ** 2)",
        "(-2) ** 2",
        "-(2 ** 2)",
        "(if true then 3 else 4) + 1",
        "([1] + [2])[1]",
        "(false or true) and false",
        "!(true and false)",
        "(not true) == false",
        "(3 |> _ + 1) * 2",
        "3 |> (_ |> _ * 2)",
        "7i32",
        "-3",
        "0.(3)...",
        "123.123(1234)...",
        "123.1234...",
        "if true then 42 else 0",
        "[x * 2 for (x in [1, 2, 3])]",
        "{x: x * 2 for (x in [1, 2, 3])}[3]",
        "len({x * 2 for (x in [1, 2, 3])})",
        "(1, 2, 3)[1]",
        "b\"abc\"[1]",
        "[1, 2, 3, 4][1:4:2]",
        "3 |> _ * 2",
        "(do (x) { x + 1 })(41)",
        "std.iter.to_list((x + 1 for (x in [1, 2, 3])))",
        "f\"answer={6 * 7}\"",
        "false and missing_name",
        "true or missing_name",
    ] {
        assert_eval_matches("", expression);
    }
    assert_eval_matches(
        "func combine(a, b) { a * 10 + b }",
        "combine(*[4], **{\"b\": 2})",
    );
}

#[test]
fn ast_roundtrip_preserves_declarations_and_type_contracts() {
    let source = r#"
func twice(x:: num) => num { x * 2 }
typed struct Point { let x: num let y: num }
let p = Point(3, 4)
twice(p.x + p.y)
"#;
    let expected = run_source(source).unwrap().display_string();
    for transform in ["syntax", "std.ast.parse(std.ast.unparse(syntax))"] {
        let source = format!("let syntax = std.ast.parse({source:?})\neval({transform})");
        assert_eq!(run_source(&source).unwrap().display_string(), expected);
    }
}

#[test]
fn annotations_accept_regular_calls_and_expression_forms() {
    assert_num(
        r#"
func select_type(enabled, types) { if enabled { return types[0] } return text }
func f(x:: select_type(*[true], **{"types": [num]})) => num { x + 1 }
f(41)
"#,
        "42",
    );
    assert_num(
        r#"
func f(x:: (if true then num else text)) => num { x + 1 }
f(41)
"#,
        "42",
    );
    assert_num(
        r#"
func factory() {
    let local_type = num
    func f(x:: (do () { local_type })()) { x + 1 }
    return f(41)
}
factory()
"#,
        "42",
    );
}

#[test]
fn hygienic_macro_renames_assignment_and_loop_bindings() {
    assert_num(
        r#"
macro sum(tokens) {
    let xs = std.tokens.parse(tokens)
    quote(total, item) with(xs) {
        var total = 0
        for (item in xs) { total = total + item }
        total
    }.bind(xs = xs)
}
let total = 100
let item = 1000
sum{[1, 2, 3]} + total + item
"#,
        "1106",
    );
}

#[test]
fn macros_support_anonymous_functions_and_comprehensions() {
    assert_num(
        r#"
macro apply(tokens) {
    let e = std.tokens.parse(tokens)
    quote with(e) { (do (x) { x + 2 })(e) }.bind(e = e)
}
let n = 40
apply{n}
"#,
        "42",
    );
    assert_num(
        r#"
macro count(tokens) {
    let xs = std.tokens.parse(tokens)
    quote with(xs) { len(xs) }.bind(xs = xs)
}
count{[x * 2 for (x in [1, 2, 3])]}
"#,
        "3",
    );
}

#[test]
fn eval_preserves_the_callers_execution_state() {
    assert_num(
        r#"
func f(n) {
    let x = n + 1
    let y = eval(quote { x + 2 })
    return x + y
}
f(10) + f(20)
"#,
        "68",
    );
    assert_num(
        r#"
macro identity(tokens) {
    let e = std.tokens.parse(tokens)
    quote with(e) { e }.bind(e = e)
}
func f() {
    try { identity{missing_name} } catch (err: NameError) { }
    return identity{42}
}
f()
"#,
        "42",
    );
}

#[test]
fn ast_walk_visits_children_of_all_expression_forms() {
    assert_num(
        r#"
var numbers = 0
func visitor(node) {
    match (ast_struct(node)) { case AstNumber { value } { numbers = numbers + 1 } }
}
std.ast.walk(std.ast.parse("(do (x) { x + 1 })(2)"), visitor)
numbers
"#,
        "2",
    );
}

#[test]
fn enum_constants_use_the_shared_constant_evaluator() {
    assert_num(
        r#"
const BASE = 1 << 4
const func twice(x) { x * 2 }
enum Flags { A = BASE + 1 B = twice(BASE) C }
Flags.A.__value__ + Flags.B.__value__ + Flags.C.__value__
"#,
        "82",
    );
}

#[test]
fn sized_literals_have_the_same_const_and_runtime_type() {
    assert_bool("const x = 7i32\ntype(x) == type(7i32)", true);
}

#[test]
fn generic_annotations_substitute_inside_ordinary_calls() {
    assert_num(
        r#"
func identity_type(t) { t }
typed struct Box[T] { var value: identity_type(T) }
let box = Box[num](3)
box.value = 4
box.value
"#,
        "4",
    );
}

#[test]
fn generic_substitution_traverses_macro_arguments_and_nested_functions() {
    assert_bool(
        r#"
macro evaluate(tokens) {
    let e = std.tokens.parse(tokens)
    quote with(e) { e }.bind(e = e)
}
var saved = 0
func build[T](value: T) {
    func nested(v) { saved = v }
    nested(evaluate{value})
    return saved == value
}
build[num](42)
"#,
        true,
    );
}

#[test]
fn eval_and_macros_share_mutable_caller_bindings() {
    assert_num(
        r#"
func f() {
    var x = 1
    eval(quote { x = x + 1 })
    return x
}
f()
"#,
        "2",
    );
    assert_num(
        r#"
macro increment(tokens) {
    let e = std.tokens.parse(tokens)
    quote with(e) { e }.bind(e = e)
}
func f() {
    var x = 1
    increment{x := x + 1}
    return x
}
f()
"#,
        "2",
    );
}
