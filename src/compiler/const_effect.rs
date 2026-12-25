//! Registry of compile-time-pure builtins.
//!
//! Effect decisions live here so `const_eval` does not hard-code function names.

use crate::Result;
use crate::error::RuntimeError;
use crate::value::{FrozenValue, Num, Value, ValueKey};

pub fn is_pure_builtin(name: &str) -> bool {
    lookup(name).is_some()
        && crate::api_registry::BUILTINS
            .iter()
            .any(|(builtin, _)| *builtin == name)
}

pub fn eval_pure_builtin(name: &str, args: &[Value]) -> Result<Value> {
    let builtin = lookup(name)
        .ok_or_else(|| RuntimeError::msg(format!("`{name}` is not a compile-time-pure builtin")))?;
    (builtin.eval)(args)
}

struct PureBuiltin {
    name: &'static str,
    eval: fn(&[Value]) -> Result<Value>,
}

fn lookup(name: &str) -> Option<&'static PureBuiltin> {
    PURE_BUILTINS.iter().find(|builtin| builtin.name == name)
}

static PURE_BUILTINS: &[PureBuiltin] = &[
    PureBuiltin {
        name: "len",
        eval: eval_len,
    },
    PureBuiltin {
        name: "str",
        eval: eval_str,
    },
    PureBuiltin {
        name: "int",
        eval: eval_int,
    },
];

fn one_arg<'a>(name: &str, args: &'a [Value]) -> Result<&'a Value> {
    if args.len() != 1 {
        return Err(RuntimeError::msg(format!(
            "compile-time {name} expects one argument"
        )));
    }
    Ok(&args[0])
}

fn eval_len(args: &[Value]) -> Result<Value> {
    let value = one_arg("len", args)?;
    let len = match value {
        Value::Tuple(values) => values.len(),
        Value::Text(text) => text.chars().count(),
        Value::Bytes(bytes) => bytes.len(),
        Value::Frozen(frozen) => match frozen.as_ref() {
            FrozenValue::List(values) => values.len(),
            FrozenValue::Dict(values) => values.len(),
            FrozenValue::Set(values) => values.len(),
        },
        _ => {
            return Err(RuntimeError::msg(
                "compile-time len requires a sequence or collection",
            ));
        }
    };
    Ok(Value::Num(Num::from_i64(len as i64)))
}

fn eval_str(args: &[Value]) -> Result<Value> {
    Ok(Value::Text(one_arg("str", args)?.print_string()))
}

fn eval_int(args: &[Value]) -> Result<Value> {
    crate::value::int_value(one_arg("int", args)?)
}

pub fn value_in(needle: &Value, haystack: &Value) -> Result<bool> {
    Ok(match haystack {
        Value::Text(text) => match needle {
            Value::Text(part) => text.contains(part),
            _ => false,
        },
        Value::Tuple(values) => values
            .iter()
            .try_fold(false, |found, item| Ok(found || item.eq(needle)?))?,
        Value::Bytes(bytes) => match needle {
            Value::Num(num) => num
                .to_i64()
                .and_then(|value| u8::try_from(value).ok())
                .is_some_and(|byte| bytes.contains(&byte)),
            Value::Bytes(part) => crate::value::bytes_contains(bytes, part),
            _ => false,
        },
        Value::Frozen(frozen) => match frozen.as_ref() {
            FrozenValue::List(values) => values
                .iter()
                .try_fold(false, |found, item| Ok(found || item.eq(needle)?))?,
            FrozenValue::Set(values) => values.contains(&ValueKey::from_value(needle)?),
            FrozenValue::Dict(values) => {
                let key = ValueKey::from_value(needle)?;
                values.iter().any(|(candidate, _)| candidate == &key)
            }
        },
        _ => {
            return Err(RuntimeError::msg(
                "compile-time `in` requires text, bytes, tuple, or a frozen collection",
            ));
        }
    })
}
