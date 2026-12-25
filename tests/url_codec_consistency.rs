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
fn encoding_and_uri_share_path_style_percent_decoding() {
    assert_text(r#"std.encoding.url_decode("a+b")"#, "a+b");
    assert_text(r#"std.uri.decode("a+b")"#, "a+b");
    assert_text(r#"std.encoding.url_decode("a%20b")"#, "a b");
    assert_text(r#"std.uri.decode("a%20b")"#, "a b");
}

#[test]
fn query_decoding_is_the_only_form_that_maps_plus_to_space() {
    assert_text(r#"std.uri.query_decode("a+b")"#, "a b");
    assert_text(r#"std.uri.query_decode("a%2Bb")"#, "a+b");
    assert_text(r#"std.uri.query_encode("a b")"#, "a+b");
    assert_text(r#"std.uri.encode("a b")"#, "a%20b");
    assert_text(r#"std.encoding.url_encode("a b")"#, "a%20b");
}
