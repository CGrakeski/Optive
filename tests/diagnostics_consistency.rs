#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
//! 诊断一致性回归集。
//!
//! 「报错质量忽好忽坏」是使用体感里最伤人的一条：好的时候有源码行、caret、
//! 调用栈；坏的时候（行号滞后、go 任务丢栈、模块内 no attribute text）会把
//! 排错方向完全带偏。本文件把关键场景集中锁死——凡涉及行号、caret、调用栈
//! 或错误文案的改动，都必须保持本文件绿色。

mod common;

use common::assert_text;
use optive::{run_source_in_vm, vm::Vm};

fn err_of(src: &str) -> String {
    let mut vm = Vm::new();
    run_source_in_vm(&mut vm, src, "<repl>")
        .expect_err("expected runtime error")
        .to_string()
}

// ---------------------------------------------------------------- 调用栈

#[test]
fn caller_frame_line_points_at_call_site() {
    // line_map 紧化曾把行号错开一位，调用者帧指向上一条语句。
    let src = "func f() {\nreturn 1 / 0\n}\nlet a = 10\nlet b = 20\nprint(f())\n";
    let msg = err_of(src);
    assert!(msg.contains("Traceback"), "missing traceback:\n{msg}");
    assert!(
        msg.contains("line 6, in <module>"),
        "caller frame should be line 6:\n{msg}"
    );
    assert!(msg.contains("print(f())"), "missing call-site line:\n{msg}");
    assert!(msg.contains("in f"), "missing callee frame:\n{msg}");
}

#[test]
fn go_task_failure_keeps_task_frames() {
    // 任务失败时栈曾被主纤程 record_error_stack 覆盖成单帧。
    let src = "func task() {\nlet x = 1\nreturn int(num.(\"nope\"))\n}\n\
               let h = go task()\nprint(await h)\n";
    let msg = err_of(src);
    assert!(
        msg.contains("line 3, in task"),
        "missing task frame:\n{msg}"
    );
    assert!(
        msg.contains("return int(num."),
        "missing failing statement:\n{msg}"
    );
    assert!(
        msg.contains("in <module>"),
        "missing awaiting frame:\n{msg}"
    );
}

#[test]
fn nested_call_chain_shows_every_frame() {
    let src = "func deep() { return [1, 2][9] }\n\
               func mid() { return deep() }\n\
               func top() { return mid() }\n\
               print(top())\n";
    let msg = err_of(src);
    assert!(msg.contains("in deep"), "missing deep frame:\n{msg}");
    assert!(msg.contains("in mid"), "missing mid frame:\n{msg}");
    assert!(msg.contains("in top"), "missing top frame:\n{msg}");
    assert!(
        msg.contains("line 4, in <module>"),
        "caller frame wrong:\n{msg}"
    );
}

// ---------------------------------------------------------------- caret 与源码行

#[test]
fn runtime_error_renders_caret_under_failing_char() {
    let src = "let d = {\"a\": 1}\nprint(d[\"b\"])\n";
    let msg = err_of(src);
    let lines: Vec<&str> = msg.lines().collect();
    let caret_line = lines.iter().rev().find(|l| l.contains('^'));
    assert!(caret_line.is_some(), "missing caret rendering:\n{msg}");
    let src_line = lines.iter().rev().find(|l| l.contains("d[\"b\"]"));
    assert!(src_line.is_some(), "missing source line echo:\n{msg}");
    // caret 与源码行等长对齐（caret 列不超过源码行长度）。
    let src = src_line.unwrap();
    let caret = caret_line.unwrap();
    let caret_col = caret.find('^').unwrap();
    assert!(
        caret_col <= src.chars().count(),
        "caret out of alignment:\n{msg}"
    );
}

#[test]
fn error_names_the_exception_type() {
    // 所有运行时错误都带异常类型前缀，不允许裸 message。
    let msg = err_of("print(1 / 0)");
    assert!(
        msg.contains("ZeroDivision") || msg.contains("division"),
        "missing division error type:\n{msg}"
    );
}

// ---------------------------------------------------------------- 曾把人带偏的文案

#[test]
fn module_internal_std_text_resolves() {
    // 模块内部 std.text 曾误报 no attribute text。
    assert_text(
        r#"
import "tests/import_fixtures/std_text_err.tive".{ shout }
shout("ok")
"#,
        "OK",
    );
}

#[test]
fn module_type_error_is_not_no_attribute_text() {
    let src = "import \"tests/import_fixtures/std_text_err.tive\".{ shout }\nshout(123)\n";
    let msg = err_of(src);
    assert!(
        !msg.contains("no attribute"),
        "module-internal std must resolve; got:\n{msg}"
    );
    assert!(
        msg.contains("shout") || msg.contains("text"),
        "error should mention the failing call or expectation:\n{msg}"
    );
}

#[test]
fn num_call_error_message_is_uniform() {
    // num.("x") 与 num.("nope") 曾是两种错误；统一为 invalid number literal。
    for bad in ["nope", "12abc", "x"] {
        let msg = err_of(&format!("print(num.(\"{bad}\"))"));
        assert!(
            msg.contains(&format!("invalid number literal: {bad}")),
            "non-uniform message for {bad}:\n{msg}"
        );
    }
}

// ---------------------------------------------------------------- 新能力的诊断质量

#[test]
fn invalid_fstring_spec_message_names_the_type() {
    let msg = err_of("let x = f\"{1:q}\"");
    assert!(
        msg.contains("unknown format type 'q'"),
        "spec error should name the type:\n{msg}"
    );
}

#[test]
fn d_spec_on_rational_says_it_needs_an_integer() {
    let msg = err_of("let x = f\"{1 / 3:d}\"");
    assert!(
        msg.contains("'d' requires an integer"),
        "message should explain the integer requirement:\n{msg}"
    );
}

#[test]
fn bin_pack_range_error_names_field_and_bounds() {
    let src = "import std.bin.{ pack }\npack(\"<H\", 70000)\n";
    let msg = err_of(src);
    assert!(
        msg.contains("out of range for 'H'"),
        "range error should name the field:\n{msg}"
    );
    assert!(
        msg.contains("0..=65535"),
        "range error should show bounds:\n{msg}"
    );
}

#[test]
fn bin_unpack_short_buffer_error_shows_counts() {
    let src = "import std.bin.{ unpack }\nunpack(\"<I\", b\"ab\")\n";
    let msg = err_of(src);
    assert!(
        msg.contains("expects 4 bytes, got 2"),
        "length error should show expected/actual:\n{msg}"
    );
}

// ------------------------------------------------- f-string 插值内行列

/// f-string 插值体由独立子解析器解析（从 1:1 起算），错误行列必须映射
/// 回源文件。字面转义在 raw 中会被解码，无法用偏移反推，因此词法器
/// 记录每个插值 `{` 的绝对位置作为映射基准。
fn parse_err_pos(src: &str) -> (usize, usize, String) {
    match optive::Parser::parse(src) {
        Ok(_) => panic!("expected parse error for: {src}"),
        Err(optive::ParseError::Message {
            line,
            column,
            message,
        }) => (line, column, message),
    }
}

#[test]
fn fstring_interp_error_maps_to_source_position() {
    // `'` 在第 2 行第 18 列；修复前误报 1:1。
    let src = "let x = 1\nprint(f\"{x} and {'a'}\")\n";
    let (line, column, msg) = parse_err_pos(src);
    assert_eq!((line, column), (2, 18), "unexpected position: {msg}");
}

#[test]
fn fstring_interp_error_survives_decoded_escapes() {
    // `\t` 在 raw 中解码为单字符，偏移法会算出 2:12；正确位置是 2:13。
    let src = "let x = 1\nprint(f\"a\\t{'a'}\")\n";
    let (line, column, msg) = parse_err_pos(src);
    assert_eq!((line, column), (2, 13), "unexpected position: {msg}");
}

#[test]
fn fstring_triple_interp_error_maps_line_across_newlines() {
    // 三引号 f-string 跨行；错误在第 3 行第 8 列。
    let src = "let x = 1\nprint(f\"\"\"line2 {x}\nline3 {'b'}\"\"\")\n";
    let (line, column, msg) = parse_err_pos(src);
    assert_eq!((line, column), (3, 8), "unexpected position: {msg}");
}

#[test]
fn fstring_local_errors_point_at_the_brace() {
    // 插值扫描失败（此处 `{` 未闭合，扫描越过闭合引号）指到该插值的 `{`，
    // 而不是 f-string 起点。
    let (line, column, msg) = parse_err_pos("let x = 1\nprint(f\"{x\")\n");
    assert_eq!((line, column), (2, 9), "unexpected position: {msg}");
    assert!(msg.contains("unterminated"), "{msg}");

    // 空表达式指到对应的 `{`。
    let (line, column, msg) = parse_err_pos("let x = 1\nprint(f\"{:2f}\")\n");
    assert_eq!((line, column), (2, 9), "unexpected position: {msg}");
    assert!(msg.contains("empty expression"), "{msg}");
}
