//! Hashing, key conversion and display helpers for values.

use num_traits::ToPrimitive;
use std::fmt;

use crate::error::RuntimeError;

use super::*;

#[must_use]
pub fn value_key_to_value(k: &ValueKey) -> Value {
    match k {
        ValueKey::Bool(b) => Value::Bool(*b),
        ValueKey::NumInt(n) => match n.to_i64() {
            Some(i) => Value::Num(Num::Small(i)),
            None => Value::Num(Num::from_bigint(n.clone())),
        },
        ValueKey::NumRat(n, d) => {
            Value::Num(Num::from_rational(BigRational::new(n.clone(), d.clone())))
        }
        ValueKey::Text(s) => Value::Text(s.clone()),
    }
}

pub fn hash_value(v: &Value) -> crate::Result<i64> {
    match v {
        Value::None => Ok(0x6a09_e667),
        Value::Bool(false) => Ok(0xbb67_ae85),
        Value::Bool(true) => Ok(0x3c6e_f372),
        Value::Num(Num::Small(n)) => Ok(*n),
        Value::Num(Num::Int(n)) => {
            use std::hash::{Hash, Hasher};
            let mut h = rustc_hash::FxHasher::default();
            n.hash(&mut h);
            Ok(h.finish() as i64)
        }
        Value::Num(Num::Rat(r)) => {
            use std::hash::{Hash, Hasher};
            let mut h = rustc_hash::FxHasher::default();
            r.numer().hash(&mut h);
            r.denom().hash(&mut h);
            Ok(h.finish() as i64)
        }
        Value::Text(s) => {
            let mut h: i64 = 0;
            for c in s.chars() {
                h = h.wrapping_mul(31).wrapping_add(c as i64);
            }
            Ok(h)
        }
        Value::Bytes(b) => {
            let mut h: i64 = 0;
            for &byte in b.iter() {
                h = h.wrapping_mul(31).wrapping_add(i64::from(byte));
            }
            Ok(h)
        }
        Value::Tuple(t) => {
            let mut h: i64 = 0x9e37_79b9;
            for elem in t.iter() {
                h = h.wrapping_mul(31).wrapping_add(hash_value(elem)?);
            }
            Ok(h)
        }
        Value::Frozen(frozen) => {
            let mut h: i64 = 0x517c_c1b7;
            match frozen.as_ref() {
                FrozenValue::List(items) => {
                    for value in items.iter() {
                        h = h.wrapping_mul(31).wrapping_add(hash_value(value)?);
                    }
                }
                FrozenValue::Dict(items) => {
                    for (key, value) in items.iter() {
                        h = h
                            .wrapping_mul(31)
                            .wrapping_add(hash_value(&value_key_to_value(key))?)
                            .wrapping_mul(31)
                            .wrapping_add(hash_value(value)?);
                    }
                }
                FrozenValue::Set(items) => {
                    for key in items.iter() {
                        h ^= hash_value(&value_key_to_value(key))?;
                    }
                }
            }
            Ok(h)
        }
        Value::Struct(s) => Err(crate::error::RuntimeError::msg(format!(
            "unhashable type: {}",
            s.def.name
        ))),
        other => Err(crate::error::RuntimeError::msg(format!(
            "unhashable type: {}",
            other.type_name()
        ))),
    }
}

pub(super) fn key_display(k: &ValueKey) -> String {
    match k {
        ValueKey::Bool(b) => b.to_string(),
        ValueKey::NumInt(n) => n.to_string(),
        ValueKey::NumRat(n, d) => format!("{n}/{d}"),
        ValueKey::Text(s) => format!("\"{s}\""),
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.display_string())
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.display_string())
    }
}

/// 将值切片转为空格分隔的显示文本，供 `print`/`eprint` 等使用。
#[must_use]
pub fn args_join_space(args: &[Value]) -> String {
    args.iter()
        .map(Value::print_string)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Language I/O has a VM context and can safely execute foreign __str__.
/// Plain diagnostic formatting above must remain free of user callbacks.
pub(crate) fn args_join_space_in_vm(vm: &mut crate::vm::Vm, args: &[Value]) -> Result<String> {
    let _ = &vm;
    args.iter()
        .map(|value| {
            #[cfg(feature = "python")]
            if let Value::Python(object) = value {
                crate::runtime::python::check_access(vm)?;
                object.refresh(vm);
                return match object.invoke(optive_python_abi::STR, &[])? {
                    Value::Text(text) => Ok(text),
                    _ => Err(RuntimeError::type_err("Python __str__ must return text")),
                };
            }
            Ok(value.print_string())
        })
        .collect::<Result<Vec<_>>>()
        .map(|parts| parts.join(" "))
}

/// 将 `Value` 解析为 `i64`（`WaitGroup.add`、`range`、`randint` 等共用）。
pub fn expect_i64(name: &str, v: &Value) -> Result<i64> {
    match v {
        Value::Num(n) => n
            .to_i64()
            .ok_or_else(|| RuntimeError::type_err(format!("{name}: expected integer"))),
        _ => Err(RuntimeError::type_err(format!("{name}: expected integer"))),
    }
}
