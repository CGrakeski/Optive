#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
mod common;

use common::{parse_err, parse_ok};
use optive::parse_program;

fn stmt_count(source: &str) -> usize {
    parse_program(source).unwrap().stmts.len()
}

#[test]
fn parse_call_subtraction_in_args() {
    parse_ok("fib(n-1)");
    parse_ok("return fib(n-1) + fib(n-2)");
}

#[test]
fn parse_empty() {
    assert_eq!(stmt_count(""), 0);
}

#[test]
fn parse_literal_number() {
    assert_eq!(stmt_count("42"), 1);
}

#[test]
fn parse_literal_string() {
    assert_eq!(stmt_count(r#""hi""#), 1);
}

#[test]
fn parse_literal_bool() {
    assert_eq!(stmt_count("true"), 1);
}

#[test]
fn parse_literal_none() {
    assert_eq!(stmt_count("none"), 1);
}

#[test]
fn parse_addition() {
    parse_ok("1 + 2");
}

#[test]
fn parse_subtraction() {
    parse_ok("1 - 2");
}

#[test]
fn parse_multiplication() {
    parse_ok("2 * 3");
}

#[test]
fn parse_division() {
    parse_ok("6 / 2");
}

#[test]
fn parse_precedence() {
    parse_ok("1 + 2 * 3");
}

#[test]
fn parse_comparison_eq() {
    parse_ok("1 == 1");
}

#[test]
fn parse_comparison_ne() {
    parse_ok("1 != 2");
}

#[test]
fn parse_comparison_lt_gt() {
    parse_ok("1 < 2");
    parse_ok("3 > 2");
}

#[test]
fn parse_comparison_le_ge() {
    parse_ok("1 <= 1");
    parse_ok("2 >= 1");
}

#[test]
fn parse_unary_neg() {
    parse_ok("-5");
}

#[test]
fn parse_unary_not_bang() {
    parse_ok("!true");
}

#[test]
fn parse_unary_not_keyword() {
    parse_ok("not x");
}

#[test]
fn parse_and_or() {
    parse_ok("a and b or c");
}

#[test]
fn parse_pipeline() {
    parse_ok("x |> f(_)");
}

#[test]
fn parse_let_decl() {
    parse_ok("let x = 1");
}

#[test]
fn parse_var_decl() {
    parse_ok("var x = 1");
}

#[test]
fn parse_const_decl() {
    parse_ok("const x = 1");
}

#[test]
fn parse_assign() {
    parse_ok("x = 1");
}

#[test]
fn parse_index_assign() {
    parse_ok("xs[0] = 1");
}

#[test]
fn parse_index_assign_var_index() {
    parse_ok("xs[i] = 1");
}

#[test]
fn parse_index_assign_var_indices() {
    parse_ok("xs[i] = xs[j]");
}

#[test]
fn parse_type_inst_expr() {
    parse_ok("Box[num](99)");
}

#[test]
fn parse_slice_expr() {
    parse_ok("xs[1:3]");
}

#[test]
fn parse_slice_step() {
    parse_ok("xs[0:5:2]");
}

#[test]
fn parse_del_index() {
    parse_ok("del xs[1]");
}

#[test]
fn parse_del_name() {
    parse_ok("del tmp");
}

#[test]
fn parse_func_decl() {
    parse_ok("func f(x) { return x }");
}

#[test]
fn parse_func_no_params() {
    parse_ok("func f() { return 1 }");
}

#[test]
fn parse_function_descriptors_between_params_and_return() {
    let program = optive::parse_program(
        r#"func worker(x) outside(1) display_as("background worker") -> int { return x }"#,
    )
    .expect("function descriptors parse");
    match &program.stmts[0].stmt {
        optive::ast::Stmt::FuncDecl { descriptors, .. } => {
            assert_eq!(descriptors.len(), 2);
            assert_eq!(descriptors[0].name, "outside");
            assert_eq!(descriptors[1].name, "display_as");
        }
        other => panic!("expected FuncDecl, got {other:?}"),
    }
}

#[test]
fn function_descriptors_reject_unknown_duplicate_and_bad_arity() {
    assert!(optive::parse_program("func a() unknown(1) {}").is_err());
    assert!(optive::parse_program("func a() outside(1) outside(2) {}").is_err());
    assert!(optive::parse_program("func a() display_as() {}").is_err());
    assert!(optive::parse_program("const func a() display_as(\"a\") {}").is_err());
}

#[test]
fn decorators_only_bind_on_the_same_line() {
    let same_line = parse_program("deco2 deco1 func f() {}").expect("same-line decorators");
    assert_eq!(same_line.stmts.len(), 1);
    match &same_line.stmts[0].stmt {
        optive::ast::Stmt::FuncDecl { decorators, .. } => assert_eq!(decorators.len(), 2),
        other => panic!("expected decorated FuncDecl, got {other:?}"),
    }

    let split_line = parse_program("deco\nfunc f() {}").expect("two separate statements");
    assert_eq!(split_line.stmts.len(), 2);
    match &split_line.stmts[1].stmt {
        optive::ast::Stmt::FuncDecl { decorators, .. } => assert!(decorators.is_empty()),
        other => panic!("expected undecorated FuncDecl, got {other:?}"),
    }
}

#[test]
fn decorator_prefix_accepts_arbitrary_expressions() {
    let program = parse_program("do (a) { a() } func b() {}")
        .expect("do expression should be accepted as a decorator");
    assert_eq!(program.stmts.len(), 1);
    match &program.stmts[0].stmt {
        optive::ast::Stmt::FuncDecl { decorators, .. } => assert_eq!(decorators.len(), 1),
        other => panic!("expected decorated FuncDecl, got {other:?}"),
    }

    parse_ok("(do(a) { a }) func identity() { 42 }");
    parse_ok("choose(true) or fallback func load() {}");
}

#[test]
fn parse_func_return_type_arrow() {
    parse_ok("func f() -> num { return 1 }");
}

#[test]
fn parse_func_return_type_fat_arrow() {
    parse_ok("func f() : wrap(_) { return 1 }");
    parse_ok("func f() => text { return \"a\" }");
    parse_ok("func f() -> text : wrap(_) { return 1 }");
    parse_ok("func f() => Result : Result(_) { return 1 }");
}

#[test]
fn parse_do_expr() {
    parse_ok("do(x) { return x }");
}

#[test]
fn parse_do_block_iife_sugar() {
    parse_ok("do { return 1 }");
    parse_ok("go do { return 2 }");
    parse_ok("await do { return 3 }");
}

#[test]
fn parse_if_stmt() {
    parse_ok("if (true) { let x = 1 }");
}

#[test]
fn parse_if_elif_else() {
    parse_ok("if (false) { } elif (true) { } else { }");
}

#[test]
fn parse_while_loop() {
    parse_ok("while (true) { break }");
}

#[test]
fn parse_match_value_case() {
    parse_ok(
        r"
match (n) {
    case (0) { 0 }
} else { 1 }
",
    );
}

#[test]
fn parse_match_list_pattern() {
    parse_ok("match (xs) { case [a, b] { a } }");
}

#[test]
fn parse_counted_loop() {
    parse_ok("loop (10) { }");
}

#[test]
fn parse_infinite_loop() {
    parse_ok("loop { break }");
}

#[test]
fn parse_for_in() {
    parse_ok("for (x in xs) { }");
}

#[test]
fn parse_break_continue() {
    parse_ok("loop { break\ncontinue }");
}

#[test]
fn parse_labeled_loop_control_without_colon() {
    parse_ok("outer for (row in rows) { for (cell in row) { break outer } }");
    parse_ok("outer while (true) { continue outer }");
    parse_ok("outer loop { break outer }");
}

#[test]
fn parse_throw() {
    parse_ok("throw none");
}

#[test]
fn parse_list_literal() {
    parse_ok("[1, 2, 3]");
}

#[test]
fn parse_empty_list() {
    parse_ok("[]");
}

#[test]
fn parse_dict_literal() {
    parse_ok("{1: 2, 3: 4}");
}

#[test]
fn parse_empty_dict() {
    parse_ok("{}");
}

#[test]
fn parse_index_access() {
    parse_ok("xs[0]");
}

#[test]
fn parse_member_access() {
    parse_ok("obj.field");
}

#[test]
fn parse_call() {
    parse_ok("f(1, 2)");
}

#[test]
fn parse_call_named_arg() {
    parse_ok("f(a = 1)");
}

#[test]
fn parse_struct_decl() {
    parse_ok("struct Point { let x\nlet y }");
}

#[test]
fn parse_variant_plain_struct_cases() {
    parse_ok(
        r"
variant Expr {
    Lit = struct { let value }
    Bin = struct { let op let left let right }
}
",
    );
}

#[test]
fn parse_typed_struct() {
    parse_ok("typed struct P { let x: num }");
}

#[test]
fn parse_struct_with_method() {
    parse_ok("struct S { func m(self) { return 1 } }");
}

#[test]
fn parse_grouped_expr() {
    parse_ok("(1 + 2)");
}

#[test]
fn parse_multiline_in_parens() {
    parse_ok("(1\n+\n2)");
}

#[test]
fn parse_multiline_list() {
    parse_ok("[1,\n2,\n3]");
}

/// `{ foo(\n x\n) }` 内换行在 () 里，不应被当成多语句块。
#[test]
fn parse_brace_call_with_newline_inside_parens() {
    parse_ok("let s = { abs(\n  -1\n) }");
}

#[test]
fn parse_type_annotation_soft() {
    parse_ok("let x: num = 1");
}

#[test]
fn parse_type_annotation_strong() {
    parse_ok("let x:: num = 1");
}

#[test]
fn parse_param_strong_type() {
    parse_ok("func f(x:: num) { return x }");
}

#[test]
fn parse_param_soft_type() {
    parse_ok("func f(x: num) { return x }");
}

#[test]
fn parse_param_type_call_annotation() {
    parse_ok("func f(x:: type(do() {})) { return x }");
}

#[test]
fn parse_param_multi_type_args() {
    parse_ok("func f(x:: dict[text, num]) { return x }");
}

#[test]
fn parse_do_strong_return() {
    parse_ok("do(x) -> num { return x }");
}

#[test]
fn parse_struct_field_strong() {
    parse_ok("struct S { var n:: num }");
}

#[test]
fn parse_struct_field_soft() {
    parse_ok("struct S { var n: num }");
}

#[test]
fn parse_err_incomplete() {
    parse_err("let x =");
}

#[test]
fn parse_err_juxtaposed_top_level_stmts() {
    parse_err("1 2 3");
    parse_err("a = 1 b = 2");
    assert_eq!(stmt_count("1\n2"), 2);
}

#[test]
fn parse_err_numeric_member() {
    parse_err("a.1");
    parse_err("a .1");
    parse_ok(".5");
    parse_ok("1+.5");
}

#[test]
fn parse_err_unclosed_paren() {
    parse_err("(1 + 2");
}

#[test]
fn parse_err_unclosed_brace() {
    parse_err("func f() { return 1");
}

#[test]
fn parse_placeholder_only_in_pipeline_or_wrapper() {
    parse_ok("x |> f(_)");
    parse_ok("func f() : wrap(_) { return 1 }");
    parse_err("_");
    parse_err("{ _ }");
    parse_err("let x = _");
}

#[test]
fn parse_ellipsis_empty_block() {
    parse_ok("func f() ...");
    parse_ok("func f() { }");
    parse_ok("func f() { ... }");
    parse_ok("if (true) ...");
    parse_ok("if (true) { ... }");

    let program = parse_program("func f() ...").expect("parse");
    match &program.stmts[0].stmt {
        optive::ast::Stmt::FuncDecl { body, .. } => {
            assert!(body.is_empty(), "bare ... in block position is empty block");
        }
        other => panic!("expected FuncDecl, got {other:?}"),
    }

    parse_err("let x = ...");
    parse_ok("try { } catch (e: ...) { }");
}

#[test]
fn parse_catch_ellipsis() {
    parse_ok("try { } catch (...) { }");
    parse_ok("try { } catch (e) { }");
    parse_ok("try { } catch (e: ...) { }");
    parse_ok("try { } catch (e: ValueError) { }");
    parse_err("try { } catch (_) { }");
    parse_err("try { } catch (e: _) { }");
}

#[test]
fn parse_import_qualified() {
    parse_ok("import std.math as math");
    parse_ok("import std.math");
}

#[test]
fn parse_import_string() {
    parse_ok(r#"import "foo/bar.tive" as bar"#);
}

#[test]
fn parse_use_items() {
    parse_ok("import std.math.{ range, abs as magnitude }");
    parse_ok("import std.math.{ range }");
    parse_ok(r#"import "foo/bar.tive".{ value }"#);
    parse_err("use std.math.{ range }");
}

#[test]
fn parse_export_declarations() {
    parse_ok("let x = 1");
    parse_ok("export let y = 2");
    parse_ok("export const C = 3");
    parse_ok("export var v = 4");
    parse_ok("export func f() { return 1 }");
    parse_ok("export struct S { let x }");
    parse_ok("export enum E { A }");
    parse_ok("export variant V { A = struct { let x } }");
    parse_ok("export protocol P { func m(self) {} }");
    parse_ok("export friend func g(x) { return x }");
    parse_ok("export macro m(x) { return x }");
    parse_ok("export typed struct T { let x: i32 }");
}

#[test]
fn parse_intern_is_not_a_visibility_keyword() {
    parse_ok("let intern = 1");
    parse_ok("intern(1)");
    parse_err("intern let x = 1");
    // `intern` is now an ordinary identifier; before `func` it can only be a
    // decorator expression, never a visibility modifier.
    let program = parse_program("intern func hidden() { return 0 }").unwrap();
    match &program.stmts[0].stmt {
        optive::ast::Stmt::FuncDecl {
            visibility,
            decorators,
            ..
        } => {
            assert_eq!(*visibility, optive::ast::Visibility::Default);
            assert_eq!(decorators.len(), 1);
        }
        other => panic!("expected func decl, got {other:?}"),
    }
}

#[test]
fn parse_export_only_on_declarations() {
    parse_err("export if (true) { print(1) }");
    parse_err("export return 1");
    parse_err("export import std.math.{ range }");
    parse_err("export import std.math as math");
    parse_err("export while (true) { break }");
    parse_err("export for (x in xs) { print(x) }");
    parse_err("export try { print(1) } catch (e) { print(e) }");
    parse_err("export match (x) { case 1 { 1 } else { 2 } }");
    parse_err("export print(1)");
    parse_err("export with (ctx) { print(1) }");
    parse_err("export 1 + 2");
    parse_err("export { print(1) }");
}

#[test]
fn parse_macro_decl() {
    parse_ok("macro sq(x) { return x }");
}

#[test]
fn parse_quote_expr() {
    parse_ok("quote { 42 }");
    parse_ok("quote(a) with (x) { eval(x) + 1 }");
}

#[test]
fn parse_macro_call() {
    parse_ok("sq{6}");
}

#[test]
fn parse_friend_func() {
    parse_ok("friend func add(x:: num) { return x + 1 }");
    parse_ok("friend func placeholder");
}

#[test]
fn parse_in_operator() {
    parse_ok("1 in xs");
}

#[test]
fn parse_with_stmt_after_call_not_decorator() {
    parse_ok(
        r"
func f(stats) {
  stats.lock()
  with (stats.lock() as g) {
    g.set(1)
  }
}
",
    );
}

#[test]
fn parse_with_destructuring_pattern() {
    parse_ok("with (resource as (head, [item, *rest])) { item }");
}

#[test]
fn parse_object_destructuring_requires_explicit_mapping() {
    parse_ok("let { x = left, y = top, **rest } = point");
    parse_ok("let { retries = 3 } = options");
    parse_err("let { name } = options");
}

#[test]
fn parse_object_destructuring_assignment() {
    parse_ok("var left = 0\n{ x = left } = point");
}

#[test]
fn parse_for_else() {
    parse_ok("for (x in xs) { print(x) } else { print(\"done\") }");
    parse_ok("outer for (x in xs) { break outer } else { print(\"done\") }");
}

#[test]
fn parse_func_with_mutex() {
    parse_ok(
        r"
func walk_into(dir, stats) {
  with (stats.lock() as g) {
    g.set(g.get() + 1)
  }
}
",
    );
}

#[test]
fn parse_for_placeholder() {
    parse_ok("for (_ in xs) { }");
    parse_ok("let weights = [0 for (_ in std.math.range(64))]");
}

#[test]
fn parse_tuple_match_pattern() {
    parse_ok(
        r#"
match (ev) {
  case ("done", rep) { rep }
}
"#,
    );
}

#[test]
fn parse_hex_literal() {
    parse_ok("let x = 0x10");
    parse_ok("print(0b1010)");
}

#[test]
fn parse_brace_assignment_is_statement_block() {
    let program = parse_program("var flag = 0\n{ flag = 123 }\nprint(flag)").unwrap();
    assert!(
        matches!(program.stmts[1].stmt, optive::ast::Stmt::Block(_)),
        "leading brace with top-level assignment must parse as a statement block"
    );
    parse_ok("{ obj.x = 1 }");
    parse_ok("{ xs[i] = 1 }");
}

#[test]
fn parse_brace_literals_unchanged() {
    parse_ok("let d = {}");
    parse_ok("let d = { a: 1, b: 2 }");
    parse_ok("let s = { 1, 2, 3 }");
}
