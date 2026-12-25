#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
//! 前端重复实现收敛后的跨入口一致性回归。

mod common;

use common::assert_text;
use optive::Parser;
use optive::ast::{Expr, ExprKind, SourceLoc};
use optive::frontend::visit::{VisitMut, walk_expr};

#[test]
fn fstring_scanner_ignores_colons_in_comments_and_strings() {
    assert_text(r#"f"{1 /* : */ + 2}""#, "3");
    assert_text("f\"{1 // : \n + 2}\"", "3");
    assert_text("f\"{\"\"\"a\":b\"\"\"}\"", "a\":b");
}

#[test]
fn fstring_scanner_handles_nested_fstrings() {
    assert_text("f\"{f\"{ \"}\" }\"}\"", "}");
}

#[test]
fn fstring_scanner_treats_hash_as_macro_delimiter_token() {
    assert_text("macro m(tokens) { quote { 42 } }\nf\"{m#{1}#}\"", "42");
}

#[test]
fn fstring_format_spec_may_contain_non_expression_fill_characters() {
    assert_text(r#"f"{1:@>5}""#, "@@@@1");
}

struct VarFinder<'a> {
    name: &'a str,
    found: Option<SourceLoc>,
}

impl VisitMut for VarFinder<'_> {
    fn expr(&mut self, expr: &mut Expr) {
        if let ExprKind::Var(name) = &expr.kind
            && name == self.name
            && self.found.is_none()
        {
            self.found = Some(expr.loc);
        }
        walk_expr(self, expr);
    }
}

fn var_loc(src: &str, name: &str) -> SourceLoc {
    let program = Parser::parse(src).expect("parse");
    let mut finder = VarFinder { name, found: None };
    for stmt in &program.stmts {
        let mut clone = stmt.clone();
        finder.stmt(&mut clone.stmt);
        if let Some(loc) = finder.found {
            return loc;
        }
    }
    panic!("no Var node named {name} in AST");
}

#[test]
fn fstring_interpolation_locations_survive_escapes_and_nested_fstrings() {
    let src = "let v = f\"\\n{missing}\"\n";
    let loc = var_loc(src, "missing");
    let byte = src.find("missing").expect("name present");
    assert_eq!((loc.line, loc.column), (1, byte + 1));

    let src = "let v = f\"{f\"{missing}\"}\"\n";
    let loc = var_loc(src, "missing");
    let byte = src.find("missing").expect("name present");
    assert_eq!((loc.line, loc.column), (1, byte + 1));
}

#[test]
fn semantic_diagnostic_in_fstring_uses_absolute_location() {
    let src = "let v = f\"\\n{missing}\"\n";
    let diagnostics = optive::semantic::analyze_source(src);
    let (line, column, message) = diagnostics
        .iter()
        .find(|(_, _, message)| message.contains("missing"))
        .expect("semantic diagnostic");
    assert_eq!((*line, *column), (1, 14));
    assert!(message.contains("missing"), "{message}");
}
