#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]

mod common;

use common::{assert_num, assert_text};
use optive::run_source;

fn assert_json_error(source: &str) {
    let error = run_source(source).expect_err("invalid JSON must be rejected");
    let message = error.to_string();
    assert!(
        message.contains("json parse"),
        "expected a json parse error, got {message:?} for {source:?}"
    );
}

#[test]
fn json_numbers_follow_the_json_grammar() {
    assert_num(r#"std.json.parse("0")"#, "0");
    assert_num(r#"std.json.parse("-0")"#, "0");
    assert_num(r#"std.json.parse("10")"#, "10");
    assert_num(r#"std.json.parse("1.25")"#, "5/4");
    assert_num(r#"std.json.parse("1e2")"#, "100");

    for invalid in ["01", "-01", "00", "1.", "-1.", "1e", "1e+", ".5", "+1"] {
        assert_json_error(&format!(r#"std.json.parse("{invalid}")"#));
    }
}

#[test]
fn json_strings_reject_raw_control_characters() {
    assert_json_error("std.json.parse(\"\\\"a\\nb\\\"\")");
    assert_json_error("std.json.parse(\"\\\"a\\tb\\\"\")");
    assert_text(r#"std.json.parse("\"a\\nb\"")"#, "a\nb");
}

#[test]
fn json_keeps_arbitrary_precision_integers() {
    assert_text(
        r#"str(std.json.parse("1234567890123456789012345678901234567890"))"#,
        "1234567890123456789012345678901234567890",
    );
}
