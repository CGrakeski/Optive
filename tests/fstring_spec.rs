#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
//! f-string 格式说明符回归：`{expr:spec}`。

mod common;

use common::{assert_text, run_err};

#[test]
fn fixed_precision() {
    assert_text(r#"f"{22 / 7:.2f}""#, "3.14");
    assert_text(r#"f"{1 / 3:.4f}""#, "0.3333");
    assert_text(r#"f"{2:.0f}""#, "2");
}

#[test]
fn scientific_and_general() {
    assert_text(r#"f"{22 / 7:e}""#, "3.142857e+00");
    assert_text(r#"f"{22 / 7:.3e}""#, "3.143e+00");
    assert_text(r#"f"{22 / 7:g}""#, "3.14286");
}

#[test]
fn integer_radix_and_grouping() {
    assert_text(r#"f"{255:x}""#, "ff");
    assert_text(r#"f"{255:X}""#, "FF");
    assert_text(r#"f"{8:o}""#, "10");
    assert_text(r#"f"{5:b}""#, "101");
    assert_text(r#"f"{1234567:,}""#, "1,234,567");
    assert_text(r#"f"{-1234567:,}""#, "-1,234,567");
}

#[test]
fn alignment_fill_and_zero_pad() {
    assert_text(r#"f"[{"ab":>6}]""#, "[    ab]");
    assert_text(r#"f"[{"ab":<6}]""#, "[ab    ]");
    assert_text(r#"f"[{"ab":^6}]""#, "[  ab  ]");
    assert_text(r#"f"[{"ab":*^6}]""#, "[**ab**]");
    assert_text(r#"f"{7:04}""#, "0007");
    assert_text(r#"f"{-7:06}""#, "-00007");
}

#[test]
fn plus_sign_and_oversized_width() {
    assert_text(r#"f"{42:+d}""#, "+42");
    assert_text(r#"f"{42:+}""#, "+42");
    assert_text(r#"f"{"abc":>2}""#, "abc");
}

#[test]
fn default_without_spec_unchanged() {
    // 不带说明符的插值行为与旧版一致（str() 语义）。
    assert_text(r#"f"{1 / 3}""#, "1/3");
    assert_text(r#"f"{[1, 2]}""#, "[1, 2]");
    assert_text(r#"f"a{"b"}c""#, "abc");
}

#[test]
fn invalid_spec_rejected() {
    run_err(r#"f"{1:q}""#);
    run_err(r#"f"{1:.}""#);
    run_err(r#"f"{:d}""#);
}

#[test]
fn d_spec_requires_integer() {
    run_err(r#"f"{1 / 3:d}""#);
}

#[test]
fn escaped_braces_still_work() {
    assert_text(r#"f"\x7B{1}\x7D""#, "{1}");
    assert_text(r#"f"{{a}}""#, "{a}");
}
