#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]

mod common;

use common::assert_text;

#[test]
fn plus_sign_is_applied_once_for_float_formatting() {
    assert_text(r#"f"{3.5:+.1f}""#, "+3.5");
    assert_text(r#"std.format.format("{:+f}", 3.5)"#, "+3.500000");
    assert_text(r#"f"{-3.5:+.1f}""#, "-3.5");
    assert_text(r#"std.format.format("{:+e}", 1.0)"#, "+1.000000e+00");
}

#[test]
fn std_format_uses_the_same_field_and_spec_split_as_fstrings() {
    assert_text(r#"std.format.format("{0:>5 }", 1)"#, "    1");
    assert_text(r#"std.format.format("{0:+.1f }", 3.5)"#, "+3.5");
    assert_text(r#"f"{1:>5 }""#, "    1");
    assert_text(r#"f"{3.5:+.1f }""#, "+3.5");
}
