#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
//! `std.bin` 回归：Python struct 风格的 pack/unpack/calcsize。

mod common;

use common::{assert_list, assert_num, run_err};

const IMPORTS: &str = "use std.bin.{ pack, unpack, calcsize }\n";

#[test]
fn calcsize_basic_layouts() {
    assert_num(
        r#"use std.bin.{ calcsize }
calcsize("<4sIHH4sI")
"#,
        "20",
    );
    assert_num(
        r#"use std.bin.{ calcsize }
calcsize("<3H")
"#,
        "6",
    );
    assert_num(
        r#"use std.bin.{ calcsize }
calcsize("<2xB")
"#,
        "3",
    );
}

#[test]
fn pack_wav_header_little_endian() {
    assert_list(
        r#"
use std.bin.{ pack, unpack }
let header = pack("<4sIHH4sI", "RIFF", 36, 1, 2, "WAVE", 16)
unpack("<4sIHH4sI", header)
"#,
        r#"[b"RIFF", 36, 1, 2, b"WAVE", 16]"#,
    );
}

#[test]
fn big_endian_flag_flips_byte_order() {
    assert_list(
        r#"
use std.bin.{ pack, unpack }
unpack("<2H", pack(">2H", 258, 772))
"#,
        r#"[513, 1027]"#,
    );
}

#[test]
fn signed_and_unsigned_roundtrip() {
    assert_list(
        r#"
use std.bin.{ pack, unpack }
unpack("<bBhHiIq", pack("<bBhHiIq", -1, 200, -2, 40000, -3, 100000, -4))
"#,
        "[-1, 200, -2, 40000, -3, 100000, -4]",
    );
}

#[test]
fn floats_roundtrip_through_exact_rationals() {
    assert_list(
        r#"
use std.bin.{ pack, unpack }
unpack("<fd", pack("<fd", 2.5, 0.5))
"#,
        "[5/2, 1/2]",
    );
}

#[test]
fn s_field_pads_with_nul_and_accepts_bytes() {
    assert_list(
        r#"
use std.bin.{ pack, unpack }
unpack("<4s", pack("<4s", "ab"))
"#,
        r#"[b"ab\x00\x00"]"#,
    );
}

#[test]
fn unpack_allows_extra_trailing_bytes() {
    assert_list(
        r#"
use std.bin.{ pack, unpack }
unpack("<H", pack("<IH", 1, 2))
"#,
        // 多余尾部字节被忽略，从头部消费 → 取到前 2 字节的 1。
        "[1]",
    );
}

#[test]
fn pack_rejects_out_of_range_instead_of_wrapping() {
    run_err("use std.bin.{ pack }\npack(\"<H\", 70000)\n");
    run_err("use std.bin.{ pack }\npack(\"<H\", -1)\n");
    run_err("use std.bin.{ pack }\npack(\"<b\", 128)\n");
}

#[test]
fn unpack_rejects_short_buffer_and_bad_types() {
    run_err("use std.bin.{ unpack }\nunpack(\"<I\", b\"ab\")\n");
    run_err("use std.bin.{ unpack }\nunpack(\"<H\", \"xy\")\n");
}

#[test]
fn unsupported_format_char_is_rejected() {
    run_err("use std.bin.{ pack }\npack(\"<z\", 1)\n");
}
