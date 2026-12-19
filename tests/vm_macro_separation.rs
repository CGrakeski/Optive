#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
mod common;

use common::{assert_num, run_err};

/// token 宏（design-token-macros.md）：宏实参是整体 token 串，模板占位符
/// 经 `.bind(...)` 绑定宏体求值的 AST；产物在调用点 eval 执行。
#[test]
fn macro_call_uses_parse_time_ast() {
    assert_num(
        r"
macro twice(tokens) {
    let e = std.tokens.parse(tokens)
    quote with (e) {
        let v = e
        v + v
    }.bind(e = e)
}
twice{21}
",
        "42",
    );
}

#[test]
fn macro_cannot_be_called_with_parens() {
    run_err(
        r"
macro m(tokens) { quote { 0 } }
m(1)
",
    );
}

#[test]
fn function_cannot_be_called_with_braces() {
    run_err(
        r"
func f(x) { return x }
f{1}
",
    );
}

#[test]
fn macro_and_function_shadowing() {
    // Later macro binding replaces func in globals; macro call uses {}.
    assert_num(
        r#"
func sq(x) { return x * x }
macro sq(tokens) {
    let e = std.tokens.parse(tokens)
    quote with (e) {
        let v = e
        v * v
    }.bind(e = e)
}
sq{3}
"#,
        "9",
    );
}

#[test]
fn macro_pow4_nested_ast_compose() {
    // 嵌套 AST 组合：pow4 生成的产物中嵌套 sq 宏调用节点，eval 执行时展开。
    assert_num(
        r#"
macro sq(tokens) {
    let e = std.tokens.parse(tokens)
    quote with (e) {
        var ex = e
        ex * ex
    }.bind(e = e)
}
macro pow4(tokens) {
    let once = "sq{" + std.tokens.unparse(tokens) + "}"
    let nested = "sq{" + once + "}"
    let e = std.tokens.parse(std.tokens.lex(nested))
    quote with (e) {
        let v = e
        v
    }.bind(e = e)
}
pow4{2}
"#,
        "16",
    );
}

#[test]
fn macro_variadic_count() {
    // 新规格：宏参数恰好 1 个 token 串；切分由宏体 split_commas 完成。
    assert_num(
        r"
macro COUNT(tokens) {
    let parts = std.tokens.split_commas(tokens)
    quote with (p) {
        len(p)
    }.bind(p = parts)
}
COUNT{1, 2, 3}
",
        "3",
    );
}
