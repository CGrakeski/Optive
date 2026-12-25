//! `docs/design-token-macros.md` §10 验收用例，逐条对应。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use optive::run_source;
use std::sync::{Arc, Mutex};

fn stdout_of(source: &str) -> String {
    let buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let buf2 = buf.clone();
    let sink = optive::vm::OutputSink::new(move |_stream, text| {
        buf2.lock().unwrap().extend_from_slice(text.as_bytes());
    });
    let mut vm = optive::vm::Vm::new();
    vm.set_output_sink(sink);
    optive::run_source_in_vm(&mut vm, source, "<test>").unwrap();
    let out = buf.lock().unwrap().clone();
    String::from_utf8(out).unwrap()
}

/// §10.1 运行期宏：新语句。
#[test]
fn sec_10_1_runtime_macro_unless() {
    let src = r#"
macro unless(tokens) {
    let parts = std.tokens.split_commas(tokens)
    let cond = std.tokens.parse(parts[0])
    let body = std.tokens.parse(parts[1])
    quote with(a, b) { if (not (a)) b }.bind(a = cond, b = body)
}
var x = -1
unless{x > 0} { print("非正数") }
x = 1
unless{x > 0} { print("非正数") }
"#;
    assert_eq!(stdout_of(src), "非正数\n");
}

/// §10.2 const macro：编译期展开 + 卫生（占位符 n/body、卫生名 i）。
#[test]
fn sec_10_2_const_macro_hygiene() {
    let src = r#"
const macro repeat(tokens) {
    let parts = std.tokens.split_commas(tokens)
    let n = std.tokens.parse(parts[0])
    let body = std.tokens.parse(parts[1])
    quote(i) with(n, body) { for (i in std.math.range(n)) body }.bind(n = n, body = body)
}
let i = "outer"
repeat{3} { print(i) }
print(i)
"#;
    assert_eq!(stdout_of(src), "outer\nouter\nouter\nouter\n");
}

/// §10.3 bind 求值一次。
#[test]
fn sec_10_3_bind_evaluates_once() {
    let src = r#"
macro twice(tokens) {
    let e = std.tokens.parse(tokens)
    quote with(v) {
        {
            let t = v
            t + t
        }
    }.bind(v = e)
}
var calls = 0
func bump() {
    calls = calls + 1
    1
}
twice{bump()}
print(calls)
"#;
    assert_eq!(stdout_of(src), "1\n");
}

/// §10.4 原始界定符：内部 `{ }` 不配平也不报错。
#[test]
fn sec_10_4_raw_delimiters() {
    let src = r#"
macro raw(tokens) { quote { 0 } }
raw#{ { } }#
"#;
    run_source(src).unwrap();
}

/// §10.5 eval / eval_token。
#[test]
fn sec_10_5_eval_and_eval_token() {
    let src = r#"
let ast = std.tokens.parse(std.tokens.lex("1 + 2"))
print(eval(ast))
print(eval_token(std.tokens.lex("3 + 4")))
"#;
    assert_eq!(stdout_of(src), "3\n7\n");
}

/// §10.6 卫生不撞名（运行期重复展开）。
#[test]
fn sec_10_6_hygiene_repeated_expansion() {
    let src = r#"
macro mk(tokens) {
    quote(t) {
        {
            let t = std.tokens.parse(tokens)
            t
        }
    }.bind()
}
print(mk{1})
print(mk{2})
"#;
    assert_eq!(stdout_of(src), "1\n2\n");
}

/// §10.7 同名覆盖。
#[test]
fn sec_10_7_redeclaration_overrides() {
    let src = r#"
macro f(tokens) { quote { 1 } }
macro f(tokens) { quote { 2 } }
print(f{})
"#;
    assert_eq!(stdout_of(src), "2\n");
}

/// §10.8 错误。
#[test]
fn sec_10_8_errors() {
    // E_NOT_A_MACRO
    let err = run_source("undefined_thing{}").unwrap_err();
    assert!(err.to_string().contains("不是宏"), "{err}");
    // E_MACRO_ARITY
    let err = run_source("macro g(a, b) { quote { 0 } }").unwrap_err();
    assert!(err.to_string().contains("1 个参数"), "{err}");
    // E_NAME_IN_BOTH_LISTS
    let err = run_source("quote(t) with(t) { }").unwrap_err();
    assert!(err.to_string().contains("不得同名"), "{err}");
    // E_BIND_UNKNOWN_PLACEHOLDER
    let err = run_source(
        r#"
let q = quote with(a) { a }
q.bind(z = 1)
"#,
    )
    .unwrap_err();
    assert!(err.to_string().contains("未在 with 中声明"), "{err}");
}

/// std.tokens 构造器与切分。
#[test]
fn tokens_api_smoke() {
    let src = r#"
let t = std.tokens.ident("foo")
print(std.tokens.kind(t))
print(std.tokens.value(t))
print(std.tokens.is_ident(t))
let toks = std.tokens.lex("a, (b, c), d")
print(std.tokens.len(toks))
let padded = std.tokens.concat([std.tokens.newline()], toks)
print(std.tokens.len(std.tokens.trim(padded)))
"#;
    let out = stdout_of(src);
    assert!(out.contains("ident"), "{out}");
    assert!(out.contains("foo"), "{out}");
    assert!(out.contains("true"), "{out}");
    assert!(out.contains("9"), "{out}");
    assert!(out.contains("9\n9"), "{out}");
}

/// §7.4 卫生名调试呈现：错误消息中 `__q_<id>_<name>` 显示为 `<name>`。
#[test]
fn sec_7_4_hygienic_names_hidden_in_errors() {
    let err = run_source(
        r#"
macro boom(tokens) {
    let e = std.tokens.parse(tokens)
    quote(t) with(e) { t + e }.bind(e = e)
}
boom{1}
"#,
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("undefined name: t"), "{msg}");
    assert!(!msg.contains("__q_"), "{msg}");
}

/// GC 回归：指令内嵌常量（quote 的占位符列表）不进 GC 跟踪表。
/// 曾在 tracked_count 越过阈值（默认 4096）后被误清空，
/// 导致高频运行期宏调用报 "占位符未在 with 中声明"。
#[test]
fn gc_constant_survival_macro_calls() {
    let src = r#"
macro double(tokens) {
    let e = std.tokens.parse(tokens)
    quote with(v) {
        {
            let t = v
            t + t
        }
    }.bind(v = e)
}
var s = 0
loop (5000) {
    s = s + double{21}
}
print(s)
"#;
    assert_eq!(stdout_of(src), "210000\n");
}

/// const macro 与运行期宏共存：const 展开器只展开 const 调用，
/// 运行期宏调用必须留给 codegen 的 eval 路径（此前会被展开器误吞，
/// 报 "宏 ... 在此处不可见"）。
#[test]
fn const_macro_coexists_with_runtime_macro() {
    let src = r#"
macro triple(tokens) {
    let e = std.tokens.parse(tokens)
    quote with(v) { v * 3 }.bind(v = e)
}
const macro mk(tokens) {
    let n = std.tokens.parse(tokens)
    quote with(v) { v + 1 }.bind(v = n)
}
// const 展开只作用于编译期 AST；运行期宏的 token 串是原始片段，
// 其内部不会（也不应）被 const 展开——两者只能并排使用，不能嵌套。
let a = mk{4}
print(triple{a})
"#;
    assert_eq!(stdout_of(src), "15\n");
}

/// 编译期宏在运行期被调用（如嵌在运行期宏的 token 串内）：
/// 给出专用错误 E_CONST_MACRO_RUNTIME，而非笼统的"不是宏"。
#[test]
fn const_macro_runtime_call_has_clear_error() {
    let src = r#"
macro triple(tokens) {
    let e = std.tokens.parse(tokens)
    quote with(v) { v * 3 }.bind(v = e)
}
const macro mk(tokens) {
    let n = std.tokens.parse(tokens)
    quote with(v) { v + 1 }.bind(v = n)
}
triple{mk{4}}
"#;
    let err = optive::run_source(src).expect_err("expected runtime error");
    assert!(
        err.message().contains("编译期宏 `mk` 不能在运行期调用"),
        "unexpected error: {}",
        err.message()
    );
}

/// 语法糖：`with(v = e, w)` 内联绑定等价于产物 `.bind(v = e)`；
/// 糖之后可继续链式 `.bind`（链式 bind 现保持 QuoteExpr 形态）。
#[test]
fn quote_with_inline_binding_sugar() {
    let src = r#"
macro double(tokens) {
    let e = std.tokens.parse(tokens)
    quote with (v = e) {
        {
            let t = v
            t + t
        }
    }
}
print(double{21})

macro sugar_then_bind(tokens) {
    let e = std.tokens.parse(tokens)
    quote with (v = e, w) { v + w }.bind(w = 100)
}
print(sugar_then_bind{5})

macro chain(tokens) {
    let e = std.tokens.parse(tokens)
    quote with (v, w) { v + w }.bind(v = e).bind(w = 100)
}
print(chain{5})
"#;
    assert_eq!(stdout_of(src), "42\n105\n105\n");
}

#[test]
fn token_categories_are_consistent_across_kind_and_predicates() {
    let src = r##"
let ell = std.tokens.lex("...")
print(std.tokens.kind(ell[0]))
print(std.tokens.is_punct(ell[0]))
print(std.tokens.is_op(ell[0]))
print(std.tokens.is_keyword(ell[0]))
let ph = std.tokens.lex("_")
print(std.tokens.kind(ph[0]))
print(std.tokens.is_punct(ph[0]))
print(std.tokens.is_keyword(ph[0]))
let hash = std.tokens.lex("#")
print(std.tokens.kind(hash[0]))
print(std.tokens.is_punct(hash[0]))
print(std.tokens.kind(std.tokens.punct("...")))
print(std.tokens.kind(std.tokens.punct("_")))
print(std.tokens.kind(std.tokens.punct("#")))
print(std.tokens.is_ident(std.tokens.ident("_α1")))
"##;
    assert_eq!(
        stdout_of(src),
        "punct\ntrue\nfalse\nfalse\npunct\ntrue\nfalse\npunct\ntrue\npunct\npunct\npunct\ntrue\n"
    );
}

#[test]
fn ellipsis_placeholder_and_hash_are_punct_constructors() {
    for symbol in ["...", "_", "#"] {
        run_source(&format!("std.tokens.punct({symbol:?})")).expect("punct constructor");
    }
    assert!(run_source(r#"std.tokens.op("...")"#).is_err());
    assert!(run_source(r#"std.tokens.ident("_")"#).is_err());
}
