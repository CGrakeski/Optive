#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
mod common;

use common::{assert_bool, assert_num, assert_text, run_err};

#[test]
fn macro_sq_expands_at_call_site() {
    assert_num(
        r"
macro sq(tokens) {
    let e = std.tokens.parse(tokens)
    quote(ex) with (e) {
        var ex = e
        ex * ex
    }.bind(e = e)
}
n = 6
sq{n}
",
        "36",
    );
}

#[test]
fn macro_identity_returns_ast_param() {
    assert_num(
        r"
macro identity(tokens) {
    let e = std.tokens.parse(tokens)
    quote with (e) { e }.bind(e = e)
}
identity{6}
",
        "6",
    );
}

#[test]
fn macro_identity_preserves_fstring() {
    assert_text(
        r#"
macro identity(tokens) {
    let e = std.tokens.parse(tokens)
    quote with (e) { e }.bind(e = e)
}
identity{ f"n={1 + 1}" }
"#,
        "n=2",
    );
}

#[test]
fn quote_literal_eval() {
    assert_num(
        r"
eval(quote { 42 })
",
        "42",
    );
}

#[test]
fn quote_with_binding() {
    assert_num(
        r"
x = 5
macro inc(tokens) {
    let e = std.tokens.parse(tokens)
    quote with (e) { e + 1 }.bind(e = e)
}
inc{x}
",
        "6",
    );
}

#[test]
fn quote_hygienic_name() {
    assert_num(
        r"
macro double_it(tokens) {
    let e = std.tokens.parse(tokens)
    quote(a) with (e) {
        var a = e
        a + a
    }.bind(e = e)
}
double_it{5}
",
        "10",
    );
}

#[test]
fn macro_forty_two_quote_block() {
    assert_num(
        r"
macro forty_two() {
    return quote {
        42
    }
}
forty_two{}
",
        "42",
    );
}

#[test]
fn macro_nested_call() {
    assert_num(
        r"
macro sq(tokens) {
    let e = std.tokens.parse(tokens)
    quote(ex) with (e) {
        var ex = e
        ex * ex
    }.bind(e = e)
}
sq{sq{2}}
",
        "16",
    );
}

#[test]
fn eval_ast_var_ref() {
    assert_num(
        r"
a = 7
eval(quote { a })
",
        "7",
    );
}

#[test]
fn ast_struct_var_ref() {
    assert_text(
        r#"
macro inspect(tokens) {
    let e = std.tokens.parse(tokens)
    let nm = match (ast_struct(e)) {
        case AstVarRef { name } {
            name
        }
    } else {
        "other"
    }
    quote with(r) { r }.bind(r = nm)
}
let v = 99
inspect{v}
"#,
        "v",
    );
}

#[test]
fn macro_param_ast_kind_strict() {
    run_err(
        r#"
macro inspect(x:: VarRefNode) {
    return quote(ex) with (x) {
        return "ok"
    }
}
inspect{42}
"#,
    );
}

#[test]
fn type_of_ast_value() {
    assert_bool(
        r"
type(quote { 1 }) == AST
",
        true,
    );
}

#[test]
fn std_ast_parse() {
    assert_num(
        r#"
import std.ast.{parse}
ast = parse("1 + 2")
eval(ast)
"#,
        "3",
    );
}

#[test]
fn quote_captures_sized_literal_binding() {
    assert_text(
        r#"
let n = 7i32
let q = quote { n }
type(eval(q))
"#,
        "i32",
    );
    assert_bool(
        r#"
let n = 7i32
let q = quote { n }
eval(q) == 7i32
"#,
        true,
    );
    assert_num(
        r#"
let n = 0x8000000000000000
let q = quote { n }
eval(q)
"#,
        "9223372036854775808",
    );
}

#[test]
fn quote_binding_ast_roundtrips_sized_values() {
    use optive::runtime_ast::{quote_binding_to_value, value_to_quote_binding_ast};
    use optive::sized::SizedNum;
    use optive::value::Value;

    for value in [
        Value::Sized(SizedNum::I32(1)),
        Value::Sized(SizedNum::U64(16)),
    ] {
        let ast = value_to_quote_binding_ast(&value).expect("sized binding ast");
        assert_eq!(ast.text, value.display_string());
        let restored = quote_binding_to_value(&ast).expect("sized binding value");
        assert_eq!(restored.display_string(), value.display_string());
        assert!(matches!(restored, Value::Sized(_)));
    }
}
