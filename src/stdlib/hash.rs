//! `std.hash` 摘要与 HMAC。

use crate::shared::Shared;
use crate::value::{ModuleObject, Value};
use crate::vm::Vm;
use crate::Result;

use super::{builtin, expect_text, expect_text_or_bytes, submodule};

pub(super) fn build_hash_module() -> Shared<ModuleObject> {
    submodule(
        "hash",
        &[
            ("md5", builtin(hash_md5)),
            ("sha256", builtin(hash_sha256)),
            ("sha512", builtin(hash_sha512)),
            ("hmac", builtin(hash_hmac)),
        ],
    )
}

fn hash_md5(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    use digest::Digest;
    use md5::Md5;
    let bytes = expect_text_or_bytes("md5", args, 0)?;
    let digest = Md5::digest(&bytes);
    Ok(Value::Text(hex::encode(digest)))
}

fn hash_sha256(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    use sha2::{Digest, Sha256};
    let bytes = expect_text_or_bytes("sha256", args, 0)?;
    let digest = Sha256::digest(&bytes);
    Ok(Value::Text(hex::encode(digest)))
}

fn hash_sha512(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    use sha2::{Digest, Sha512};
    let bytes = expect_text_or_bytes("sha512", args, 0)?;
    let digest = Sha512::digest(&bytes);
    Ok(Value::Text(hex::encode(digest)))
}

fn hash_hmac(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    use hmac::{Hmac, Mac};
    use sha2::{Sha256, Sha512};
    if args.len() != 3 {
        return Err(crate::error::RuntimeError::type_err(
            "hmac requires (key, msg, algo)",
        ));
    }
    let key = expect_text_or_bytes("hmac", args, 0)?;
    let msg = expect_text_or_bytes("hmac", args, 1)?;
    let algo = expect_text("hmac", args, 2)?;
    match algo.as_str() {
        "sha256" => {
            type H = Hmac<Sha256>;
            let mut mac = H::new_from_slice(&key)
                .map_err(|e| crate::error::RuntimeError::msg(format!("hmac key error: {e}")))?;
            mac.update(&msg);
            Ok(Value::Text(hex::encode(mac.finalize().into_bytes())))
        }
        "sha512" => {
            type H = Hmac<Sha512>;
            let mut mac = H::new_from_slice(&key)
                .map_err(|e| crate::error::RuntimeError::msg(format!("hmac key error: {e}")))?;
            mac.update(&msg);
            Ok(Value::Text(hex::encode(mac.finalize().into_bytes())))
        }
        other => Err(crate::error::RuntimeError::value_err(format!(
            "hmac unsupported algo '{other}' (use sha256 or sha512)"
        ))),
    }
}
