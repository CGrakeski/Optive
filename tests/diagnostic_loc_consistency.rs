#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
//! 跨层诊断位置一致性回归集。
//!
//! 不变式：每个 AST 节点都带**绝对源码位置**。这条不变式必须从解析一路
//! 保持到调用栈渲染——任何一层各自换算一次相对坐标，都会让同一个错误在
//! AST / 语义诊断 / LSP 诊断 / 运行时 traceback 四个层面指到不同地方。
//!
//! 本文件对同一份源码，同时断言四层报告的行号（与能拿到的列号）一致，
//! 且指向真实出错位置。覆盖 f-string 插值——唯一会产生「独立解析子源码」
//! 的地方，也是这条不变式最容易被破坏的入口。

mod common;

use optive::ast::{Expr, ExprKind, SourceLoc};
use optive::frontend::visit::{walk_expr, VisitMut};
use optive::{lsp, semantic, Parser};

/// 收集所有 AST 表达式节点的 loc（含 f-string 插值内的子树）。
#[derive(Default)]
struct LocCollector(Vec<SourceLoc>);

impl VisitMut for LocCollector {
    fn expr(&mut self, expr: &mut Expr) {
        self.0.push(expr.loc);
        walk_expr(self, expr);
    }
}

fn all_expr_locs(src: &str) -> Vec<SourceLoc> {
    let program = Parser::parse(src).expect("parse");
    let mut collector = LocCollector::default();
    for stmt in &program.stmts {
        // LocatedStmt.stmt 不可变；克隆整棵语句树后遍历。
        let mut clone = stmt.clone();
        collector.stmt(&mut clone.stmt);
    }
    collector.0
}

/// 找出 AST 中第一个名为 `name` 的 Var 节点的 loc（含 f-string 插值子树）。
fn interp_var_loc(src: &str, name: &str) -> SourceLoc {
    struct Finder<'a> {
        name: &'a str,
        found: Option<SourceLoc>,
    }
    impl VisitMut for Finder<'_> {
        fn expr(&mut self, expr: &mut Expr) {
            if let ExprKind::Var(v) = &expr.kind {
                if v == self.name && self.found.is_none() {
                    self.found = Some(expr.loc);
                }
            }
            walk_expr(self, expr);
        }
    }
    let program = Parser::parse(src).expect("parse");
    let mut finder = Finder { name, found: None };
    for stmt in &program.stmts {
        let mut clone = stmt.clone();
        finder.stmt(&mut clone.stmt);
        if let Some(loc) = finder.found {
            return loc;
        }
    }
    panic!("no Var node named {name} in AST");
}

fn runtime_traceback(src: &str) -> String {
    let mut vm = optive::vm::Vm::new();
    optive::run_source_in_vm(&mut vm, src, "<test>")
        .expect_err("expected runtime error")
        .to_string()
}

// --------------------------------------------------------- 不变式：非零绝对坐标

#[test]
fn all_ast_nodes_have_absolute_source_positions() {
    let src = concat!(
        "let x = 1\n",
        "let y = 2\n",
        "print(f\"outer {x} inner {y + 3:.2f}\")\n",
    );
    for loc in all_expr_locs(src) {
        assert!(loc.line >= 1, "AST node has relative/zero line: {loc:?}");
        assert!(loc.column >= 1, "AST node has relative/zero column: {loc:?}");
    }
}

#[test]
fn interpolated_nodes_carry_the_enclosing_source_position() {
    // x 出现在第 3 行第 13 列：print(f"outer {x}...")
    let src = "let x = 1\nlet y = 2\nprint(f\"outer {x} inner {y + 3:.2f}\")\n";
    let loc = interp_var_loc(src, "x");
    assert_eq!(loc.line, 3, "interpolated AST node lost its absolute line");
    assert_eq!(loc.column, 16, "interpolated AST node lost its absolute column");
}

// --------------------------------------------------------- 语义诊断 / LSP 一致

#[test]
fn semantic_and_lsp_diagnostics_agree_on_interp_position() {
    // no_such_name 在第 2 行第 18 列。
    let src = "let x = 1\nprint(f\"{x} and {no_such_name}\")\n";
    let semantic = semantic::analyze_source(src);
    let lsp = lsp::diagnostics(src, "t.tive");

    let semantic_hit = semantic
        .iter()
        .find(|(_, _, m)| m.contains("no_such_name"))
        .expect("semantic diagnostic");
    let lsp_hit = lsp
        .iter()
        .find(|(_, _, m)| m.contains("no_such_name"))
        .expect("lsp diagnostic");

    assert_eq!((semantic_hit.0, semantic_hit.1), (2, 18), "semantic position");
    assert_eq!((lsp_hit.0, lsp_hit.1), (2, 18), "lsp position");
    assert_eq!(
        (semantic_hit.0, semantic_hit.1),
        (lsp_hit.0, lsp_hit.1),
        "semantic and LSP must agree"
    );
}

// --------------------------------------------------------- 运行时 traceback 一致

#[test]
fn runtime_traceback_points_at_the_interpolated_expression() {
    // 1 / 0 在第 3 行；traceback 必须指第 3 行而不是插值内的相对 1:1。
    let src = "let x = 1\nprint(\"before\")\nprint(f\"{x} and {1 / 0}\")\n";
    let msg = runtime_traceback(src);
    assert!(
        msg.contains("line 3, in <module>"),
        "traceback line should be 3:\n{msg}"
    );
    assert!(
        !msg.contains("line 1, in <module>"),
        "traceback must not use the interpolation-relative line:\n{msg}"
    );
}

#[test]
fn nested_fstring_traceback_uses_the_enclosing_line() {
    let src = "let a = 1\nlet b = 2\nprint(f\"outer={a} inner={f\"{1 / 0}\"}\")\n";
    let msg = runtime_traceback(src);
    assert!(
        msg.contains("line 3, in <module>"),
        "nested f-string traceback line should be 3:\n{msg}"
    );
}

// --------------------------------------------------------- 跨行插值

#[test]
fn multiline_interpolation_stays_absolute_at_each_layer() {
    let src = "let x = 1\nprint(f\"\"\"first {x}\nsecond {no_such_name}\"\"\")\n";
    let semantic = semantic::analyze_source(src);
    let hit = semantic
        .iter()
        .find(|(_, _, m)| m.contains("no_such_name"))
        .expect("semantic diagnostic");
    assert_eq!((hit.0, hit.1), (3, 9), "semantic position on second source line");

    let lsp = lsp::diagnostics(src, "t.tive");
    let lsp_hit = lsp
        .iter()
        .find(|(_, _, m)| m.contains("no_such_name"))
        .expect("lsp diagnostic");
    assert_eq!((lsp_hit.0, lsp_hit.1), (hit.0, hit.1), "LSP agrees with semantic");
}
