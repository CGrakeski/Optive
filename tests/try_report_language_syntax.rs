#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
mod common;

use common::{assert_bool, assert_list, assert_num, assert_text, kinds, parse_err, run_err, value};
use optive::{TokenKind, token::KEYWORDS};

#[test]
fn removed_keywords_lex_as_identifiers() {
    assert_eq!(kinds("gen handle snap"), vec![TokenKind::Identifier; 3]);
    for keyword in ["gen", "handle", "snap"] {
        assert!(
            !KEYWORDS.contains(&keyword),
            "`{keyword}` must not be a keyword"
        );
    }
}

#[test]
fn gen_is_an_ordinary_identifier() {
    assert_num("let gen = 41\ngen + 1", "42");
    assert_num("func gen(x) { return x + 1 }\ngen(41)", "42");
    assert_num(
        r"
var gen = 1
func bump() {
    gen = gen + 1
}
bump()
bump()
gen
",
        "3",
    );
    assert_num(
        r"
struct Holder {
    let gen
}
Holder(5).gen
",
        "5",
    );
}

#[test]
fn gen_is_not_a_generator_declaration_keyword() {
    // `gen` is now an ordinary identifier; `gen func` is only a decorated
    // function (and fails at runtime because the decorator `gen` is undefined),
    // never a generator declaration.
    for source in [
        "gen func g() { yield 1 }",
        "gen do() { yield 1 }",
        "export gen func g() { yield 1 }",
        "func g() { gen func inner() { yield 1 } }\ng()",
    ] {
        run_err(source);
    }
    // `with make` only accepts `func` or `do`.
    parse_err("with make gen func g() { yield 1 }");
}

#[test]
fn handle_and_snap_expressions_are_rejected() {
    for source in [
        "handle 5",
        "handle boom() is none",
        "snap 42",
        "snap none",
        "snap maybe(3)",
        "let x = handle 5",
        "let x = snap none",
        "let x = (handle 5)",
        "let x = (snap none)",
        "func f() { return (handle 1 / 0) }",
        "func f() { return (snap none) }",
    ] {
        parse_err(source);
    }
}

#[test]
fn func_with_yield_is_automatically_a_generator() {
    assert_eq!(
        value(
            r"
func count() {
    yield 1
    yield 2
}
type(count())
"
        )
        .display_string(),
        "iterator"
    );
    assert_num(
        r"
func count() {
    yield 10
    yield 20
}
let it = count()
next(it) + next(it)
",
        "30",
    );
    assert_num(
        r"
func count(n) {
    var i = 0
    while (i < n) {
        yield i
        i = i + 1
    }
}
var sum = 0
for (x in count(4)) {
    sum = sum + x
}
sum
",
        "6",
    );
}

#[test]
fn with_make_func_with_yield_is_a_generator() {
    assert_num(
        r"
with make func g() {
    yield 7
}
let it = g()
next(it)
",
        "7",
    );
}

#[test]
fn do_with_yield_is_still_a_generator() {
    assert_list(
        r"
let g = do() {
    yield 1
    yield 2
    yield 3
}
[x for (x in g())]
",
        "[1, 2, 3]",
    );
    assert_eq!(
        value(
            r"
let g = do {
    yield 1
    yield 2
}
type(g)
"
        )
        .display_string(),
        "iterator"
    );
    assert_num(
        r"
let g = do {
    yield 1
    yield 2
}
next(g) + next(g)
",
        "3",
    );
}

#[test]
fn nested_func_and_do_yields_do_not_make_outer_generator() {
    assert_text(
        r"
func outer() {
    func inner() {
        yield 1
    }
    return inner
}
type(outer())
",
        "function",
    );
    assert_text(
        r"
func outer() {
    let f = do() {
        yield 1
    }
    return f
}
type(outer())
",
        "function",
    );
    assert_list(
        r"
func outer() {
    func inner() {
        yield 99
    }
    yield 1
}
[x for (x in outer())]
",
        "[1]",
    );
    assert_list(
        r"
func outer() {
    let f = do() {
        yield 99
    }
    yield 1
}
[x for (x in outer())]
",
        "[1]",
    );
}

#[test]
fn func_return_semantics_survive_generator_inference() {
    assert_num("func f() { return 7 }\nf()", "7");
    assert_num("func f() => num { return 7 }\nf()", "7");
    assert_num(
        r"
func g() {
    yield 1
    return 2
}
let it = g()
next(it) + next(it)
",
        "3",
    );
    run_err(
        r"
func g() {
    yield 1
    return 2
}
let it = g()
next(it)
next(it)
next(it)
",
    );
}

#[test]
fn struct_and_enum_methods_with_yield_are_generators() {
    assert_num(
        r"
struct Seq {
    let start
    func values(self) {
        yield self.start
        yield self.start + 1
    }
}
let it = Seq(4).values()
next(it) + next(it)
",
        "9",
    );
    assert_list(
        r"
enum E {
    A
    func values(cls) {
        yield 1
        yield 2
    }
}
[x for (x in E.values())]
",
        "[1, 2]",
    );
}

#[test]
fn formatter_emits_func_for_generators_and_keeps_gen_identifier() {
    let formatted =
        optive::fmt::format_source("func count() {\n    yield 1\n}").expect("format generator");
    assert!(formatted.contains("func count()"), "{formatted}");
    assert!(!formatted.contains("gen "), "{formatted}");
    assert_num(&format!("{formatted}\nlet it = count()\nnext(it)"), "1");
    let identifier = optive::fmt::format_source("let gen = 3\ngen").expect("format gen identifier");
    assert!(identifier.contains("let gen = 3"), "{identifier}");
    assert_num(&identifier, "3");
}

#[test]
fn tokens_api_reports_removed_keywords_as_identifiers() {
    assert_bool(
        r#"
let names = ["gen", "handle", "snap"]
var ok = true
for (name in names) {
    let t = std.tokens.lex(name)[0]
    if (std.tokens.kind(t) != "ident" or std.tokens.is_keyword(t)) {
        ok = false
    }
}
ok
"#,
        true,
    );
    run_err(r#"std.tokens.keyword("gen")"#);
    run_err(r#"std.tokens.keyword("handle")"#);
    run_err(r#"std.tokens.keyword("snap")"#);
}

#[test]
fn lsp_does_not_offer_or_highlight_removed_keywords() {
    let items = optive::lsp::completion("", 0, 0);
    let labels: Vec<&str> = items
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["label"].as_str())
        .collect();
    for keyword in ["gen", "handle", "snap"] {
        assert!(
            !labels.contains(&keyword),
            "`{keyword}` still offered by completion"
        );
    }
    let diagnostics = optive::lsp::diagnostics(
        "func count() {\n    yield 1\n}\nlet gen = count()\nnext(gen)\n",
        "t.tive",
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}
