//! `std.encoding`：base64 / hex / url / gzip。

use std::sync::Arc;

use crate::Result;
use crate::shared::Shared;
use crate::value::{ModuleObject, Value};
use crate::vm::Vm;

use super::{builtin, expect_arity, expect_text, io_map, submodule};

const MAX_GZIP_OUT: u64 = 32 * 1024 * 1024;

// ---------------------------------------------------------------------------
// std.encoding —— base64 / hex / url / gzip 编解码
// ---------------------------------------------------------------------------

pub(super) fn enc_input_bytes(v: &Value) -> Result<Vec<u8>> {
    match v {
        Value::Text(s) => Ok(s.as_bytes().to_vec()),
        Value::Bytes(b) => Ok(b.as_ref().clone()),
        _ => Err(crate::error::RuntimeError::type_err(
            "expected text or bytes",
        )),
    }
}

pub(super) fn enc_base64_encode(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("base64_encode", args, 1)?;
    let data = enc_input_bytes(&args[0])?;
    use base64::Engine;
    Ok(Value::Text(
        base64::engine::general_purpose::STANDARD.encode(&data),
    ))
}

pub(super) fn enc_base64_decode(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("base64_decode", args, 1)?;
    let s = expect_text("base64_decode", args, 0)?;
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(s.as_bytes())
        .map_err(|e| crate::error::RuntimeError::value_err(format!("base64_decode: {e}")))?;
    Ok(Value::Bytes(Arc::new(bytes)))
}

pub(super) fn enc_hex_encode(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("hex_encode", args, 1)?;
    let data = enc_input_bytes(&args[0])?;
    Ok(Value::Text(hex::encode(&data)))
}

pub(super) fn enc_hex_decode(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("hex_decode", args, 1)?;
    let s = expect_text("hex_decode", args, 0)?;
    let bytes = hex::decode(s)
        .map_err(|e| crate::error::RuntimeError::value_err(format!("hex_decode: {e}")))?;
    Ok(Value::Bytes(Arc::new(bytes)))
}

/// URL 百分号编码：保留 unreserved 字符（A-Za-z0-9-._~），其余 %XX。
pub(super) fn enc_url_encode(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("url_encode", args, 1)?;
    let s = expect_text("url_encode", args, 0)?;
    Ok(Value::Text(percent_encode(&s, false)))
}

pub(super) fn enc_url_decode(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("url_decode", args, 1)?;
    let s = expect_text("url_decode", args, 0)?;
    Ok(Value::Text(percent_decode(&s, false)?))
}

/// Shared RFC 3986 percent codec for `std.encoding.url_*` and `std.uri.*`.
/// `query` is the only mode that treats `+` as a space; path-style decoding preserves it.
pub(super) fn percent_encode(text: &str, query: bool) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else if query && b == b' ' {
            out.push('+');
        } else {
            out.push('%');
            out.push(char::from(HEX[(b >> 4) as usize]));
            out.push(char::from(HEX[(b & 15) as usize]));
        }
    }
    out
}

pub(super) fn percent_decode(text: &str, query: bool) -> Result<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            if i + 2 >= bytes.len() {
                return Err(crate::error::RuntimeError::value_err(
                    "incomplete percent escape",
                ));
            }
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else if query && b == b'+' {
            out.push(b' ');
            i += 1;
        } else {
            out.push(b);
            i += 1;
        }
    }
    String::from_utf8(out)
        .map_err(|_| crate::error::RuntimeError::value_err("decoded URI is not UTF-8"))
}

pub(super) fn hex_val(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(crate::error::RuntimeError::value_err(format!(
            "invalid percent escape: '{}'",
            b as char
        ))),
    }
}

pub(super) fn enc_gzip_encode(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("gzip_encode", args, 1)?;
    let data = enc_input_bytes(&args[0])?;
    use flate2::write::GzEncoder;
    use std::io::Write;
    let mut encoder = GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder
        .write_all(&data)
        .map_err(|e| io_map("gzip_encode", e))?;
    let out = encoder.finish().map_err(|e| io_map("gzip_encode", e))?;
    Ok(Value::Bytes(Arc::new(out)))
}

pub(super) fn enc_gzip_decode(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("gzip_decode", args, 1)?;
    let data = enc_input_bytes(&args[0])?;
    use flate2::read::GzDecoder;
    use std::io::Read;
    let mut dec = GzDecoder::new(&data[..]).take(MAX_GZIP_OUT + 1);
    let mut out = Vec::new();
    dec.read_to_end(&mut out)
        .map_err(|e| io_map("gzip_decode", e))?;
    if out.len() as u64 > MAX_GZIP_OUT {
        return Err(crate::error::RuntimeError::value_err(
            "gzip_decode: decompressed output exceeds 32 MiB",
        ));
    }
    Ok(Value::Bytes(Arc::new(out)))
}

pub(super) fn build_encoding_module() -> Shared<ModuleObject> {
    submodule(
        "encoding",
        &[
            ("base64_encode", builtin(enc_base64_encode)),
            ("base64_decode", builtin(enc_base64_decode)),
            ("hex_encode", builtin(enc_hex_encode)),
            ("hex_decode", builtin(enc_hex_decode)),
            ("url_encode", builtin(enc_url_encode)),
            ("url_decode", builtin(enc_url_decode)),
            ("gzip_encode", builtin(enc_gzip_encode)),
            ("gzip_decode", builtin(enc_gzip_decode)),
        ],
    )
}
