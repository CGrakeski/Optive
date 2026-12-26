#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
mod common;

use common::{assert_bool, assert_num};
use optive::fmt::format_source;

#[test]
fn empty_set_literal_comma() {
    assert_num("len({,})", "0");
    assert_bool("1 in {,}", false);
    assert_num(
        r"
let s = {,}
s.add(1)
s.add(2)
len(s)
",
        "2",
    );
}

#[test]
fn empty_brace_still_dict() {
    assert_num(
        r#"
let d = {}
d["a"] = 1
len(d)
"#,
        "1",
    );
}

#[test]
fn fmt_empty_set_uses_comma() {
    let formatted = format_source("{,}").expect("fmt");
    assert!(
        formatted.contains("{,}"),
        "expected {{,}} in formatted output, got: {formatted}"
    );
}
