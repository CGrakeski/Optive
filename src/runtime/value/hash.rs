//! Hashing, key conversion and display helpers for values.

use num_traits::ToPrimitive;
use std::collections::HashSet;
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
        ValueKey::Variant(key) => variant_key_to_value(key),
    }
}

pub fn hash_value(v: &Value) -> crate::Result<i64> {
    hash_value_inner(v, &mut HashSet::new())
}

fn hash_value_inner(v: &Value, visiting: &mut HashSet<usize>) -> crate::Result<i64> {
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
                h = h
                    .wrapping_mul(31)
                    .wrapping_add(hash_value_inner(elem, visiting)?);
            }
            Ok(h)
        }
        Value::Frozen(frozen) => {
            let mut h: i64 = 0x517c_c1b7;
            match frozen.as_ref() {
                FrozenValue::List(items) => {
                    for value in items.iter() {
                        h = h
                            .wrapping_mul(31)
                            .wrapping_add(hash_value_inner(value, visiting)?);
                    }
                }
                FrozenValue::Dict(items) => {
                    for (key, value) in items.iter() {
                        h = h
                            .wrapping_mul(31)
                            .wrapping_add(hash_value_inner(&value_key_to_value(key), visiting)?)
                            .wrapping_mul(31)
                            .wrapping_add(hash_value_inner(value, visiting)?);
                    }
                }
                FrozenValue::Set(items) => {
                    for key in items.iter() {
                        h ^= hash_value_inner(&value_key_to_value(key), visiting)?;
                    }
                }
            }
            Ok(h)
        }
        Value::Variant(inst) => hash_variant_value(inst, visiting),
        Value::Struct(s) if is_variant_case_def(&s.def) => {
            let key = case_struct_key_from_value(s, visiting).map_err(RuntimeError::msg)?;
            Ok(hash_variant_key(&key))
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

fn hash_variant_value(
    inst: &Arc<VariantInstance>,
    visiting: &mut HashSet<usize>,
) -> crate::Result<i64> {
    let key = variant_key_from_value(inst, visiting).map_err(RuntimeError::msg)?;
    Ok(hash_variant_key(&key))
}

fn hash_bigint(value: &BigInt) -> i64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    value.hash(&mut h);
    h.finish() as i64
}

fn hash_text_like(text: &str) -> i64 {
    let mut h: i64 = 0;
    for c in text.chars() {
        h = h.wrapping_mul(31).wrapping_add(c as i64);
    }
    h
}

fn hash_bytes_like(bytes: &[u8]) -> i64 {
    let mut h: i64 = 0;
    for &byte in bytes {
        h = h.wrapping_mul(31).wrapping_add(i64::from(byte));
    }
    h
}

fn hash_field_key(key: &VariantFieldKey) -> i64 {
    match key {
        VariantFieldKey::None => 0x6a09_e667,
        VariantFieldKey::Bool(false) => 0xbb67_ae85,
        VariantFieldKey::Bool(true) => 0x3c6e_f372,
        VariantFieldKey::NumInt(value) => match value.to_i64() {
            Some(small) => small,
            None => hash_bigint(value),
        },
        VariantFieldKey::NumRat(n, d) => {
            let mut h: i64 = 0x517c_c1b7;
            h = h.wrapping_mul(31).wrapping_add(hash_bigint(n));
            h.wrapping_mul(31).wrapping_add(hash_bigint(d))
        }
        VariantFieldKey::Text(value) => hash_text_like(value),
        VariantFieldKey::Bytes(value) => hash_bytes_like(value),
        VariantFieldKey::Tuple(items) => {
            let mut h: i64 = 0x9e37_79b9;
            for item in items.iter() {
                h = h.wrapping_mul(31).wrapping_add(hash_field_key(item));
            }
            h
        }
        VariantFieldKey::Variant(key) => hash_variant_key(key),
        VariantFieldKey::TypeRef(name) => hash_text_like(name).wrapping_add(0x1234_5678),
        VariantFieldKey::TypeSpec(name, args) => {
            let mut h = hash_text_like(name).wrapping_add(0x2468_ace0);
            for arg in args.iter() {
                h = h.wrapping_mul(31).wrapping_add(hash_field_key(arg));
            }
            h
        }
    }
}

fn hash_variant_key(key: &VariantKey) -> i64 {
    let mut h: i64 = 0x1f83_d9ab;
    match &key.kind {
        VariantKeyKind::CaseStruct {
            def,
            generic_args,
            fields,
        } => {
            for byte in def.name.bytes() {
                h = h.wrapping_mul(131).wrapping_add(i64::from(byte) + 1);
            }
            h = h.wrapping_mul(31).wrapping_add(0x0c45_e000);
            for arg in generic_args {
                h = h.wrapping_mul(31).wrapping_add(hash_field_key(arg));
            }
            for field in fields {
                h = h.wrapping_mul(31).wrapping_add(hash_field_key(field));
            }
            h = h.wrapping_mul(31).wrapping_add(fields.len() as i64);
        }
        VariantKeyKind::Wrapped {
            def,
            case_idx,
            generic_args,
            payload,
            ..
        } => {
            for byte in def.name.bytes() {
                h = h.wrapping_mul(131).wrapping_add(i64::from(byte) + 1);
            }
            h = h.wrapping_mul(131).wrapping_add(*case_idx as i64 + 1);
            for arg in generic_args {
                h = h.wrapping_mul(31).wrapping_add(hash_field_key(arg));
            }
            match payload {
                VariantPayloadKey::Case {
                    generic_args,
                    fields,
                    ..
                } => {
                    h = h.wrapping_mul(31).wrapping_add(0x0c45_e100);
                    for arg in generic_args {
                        h = h.wrapping_mul(31).wrapping_add(hash_field_key(arg));
                    }
                    for field in fields {
                        h = h.wrapping_mul(31).wrapping_add(hash_field_key(field));
                    }
                    h = h.wrapping_mul(31).wrapping_add(fields.len() as i64);
                }
                VariantPayloadKey::Value(value) => {
                    h = h
                        .wrapping_mul(31)
                        .wrapping_add(0x0c45_e101)
                        .wrapping_mul(31)
                        .wrapping_add(hash_field_key(value));
                }
            }
        }
    }
    h
}

/// 将 `Variant.Case(...)` 产生的内部 case 结构体转成可哈希快照。
pub(super) fn case_struct_key_from_value(
    inst: &Arc<StructInstance>,
    visiting: &mut HashSet<usize>,
) -> std::result::Result<VariantKey, String> {
    let ptr = Arc::as_ptr(inst) as usize;
    if !visiting.insert(ptr) {
        return Err(format!(
            "unhashable type: {} (cyclic payload)",
            inst.def.display_name
        ));
    }
    let result = (|| {
        if !is_variant_case_def(&inst.def) {
            return Err(format!("unhashable type: {}", inst.def.display_name));
        }
        if inst.def.mutable_fields.iter().any(|mutable| *mutable) {
            return Err(format!(
                "unhashable type: {} (mutable payload)",
                inst.def.display_name
            ));
        }
        let generic_args = inst
            .generic_args
            .iter()
            .map(|value| VariantFieldKey::from_type_or_value(value, visiting))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let fields = inst
            .slots
            .borrow()
            .iter()
            .map(|value| VariantFieldKey::from_value(value, visiting))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(VariantKey {
            kind: VariantKeyKind::CaseStruct {
                def: inst.def.clone(),
                generic_args,
                fields,
            },
        })
    })();
    visiting.remove(&ptr);
    result
}

/// 将 variant 转成可哈希快照；仅在 variant 定义/case 稳定且 payload 全为不可变可哈希值时成功。
pub(super) fn variant_key_from_value(
    inst: &Arc<VariantInstance>,
    visiting: &mut HashSet<usize>,
) -> std::result::Result<VariantKey, String> {
    let ptr = Arc::as_ptr(inst) as usize;
    if !visiting.insert(ptr) {
        return Err(format!(
            "unhashable type: {} (cyclic payload)",
            inst.inst_name
        ));
    }
    let result = (|| {
        let generic_args = inst
            .generic_args
            .iter()
            .map(|value| VariantFieldKey::from_type_or_value(value, visiting))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let payload = match &inst.payload {
            Value::Struct(s)
                if inst
                    .def
                    .cases
                    .get(inst.case_idx)
                    .is_some_and(|case| case.struct_name == s.def.name) =>
            {
                if s.def.mutable_fields.iter().any(|mutable| *mutable) {
                    return Err(format!(
                        "unhashable type: {} (mutable payload)",
                        inst.inst_name
                    ));
                }
                let fields = s
                    .slots
                    .borrow()
                    .iter()
                    .map(|value| VariantFieldKey::from_value(value, visiting))
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                let payload_generic_args = s
                    .generic_args
                    .iter()
                    .map(|value| VariantFieldKey::from_type_or_value(value, visiting))
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                VariantPayloadKey::Case {
                    case_def: s.def.clone(),
                    generic_args: payload_generic_args,
                    fields,
                }
            }
            Value::Struct(s) => {
                return Err(format!("unhashable type: {}", s.def.display_name));
            }
            other => VariantPayloadKey::Value(VariantFieldKey::from_value(other, visiting)?),
        };
        Ok(VariantKey {
            kind: VariantKeyKind::Wrapped {
                inst_name: inst.inst_name.clone(),
                def: inst.def.clone(),
                case_idx: inst.case_idx,
                generic_args,
                payload,
            },
        })
    })();
    visiting.remove(&ptr);
    result
}

impl VariantFieldKey {
    fn from_type_or_value(
        value: &Value,
        visiting: &mut HashSet<usize>,
    ) -> std::result::Result<Self, String> {
        match value {
            Value::TypeRef(name) => Ok(Self::TypeRef(name.clone())),
            Value::TypeSpec(spec) => {
                let args = spec
                    .args
                    .iter()
                    .map(|arg| Self::from_type_or_value(arg, visiting))
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                Ok(Self::TypeSpec(spec.name.clone(), args.into()))
            }
            other => Self::from_value(other, visiting),
        }
    }

    fn from_value(
        value: &Value,
        visiting: &mut HashSet<usize>,
    ) -> std::result::Result<Self, String> {
        match value {
            Value::None => Ok(Self::None),
            Value::Bool(flag) => Ok(Self::Bool(*flag)),
            Value::Num(Num::Small(n)) => Ok(Self::NumInt((*n).into())),
            Value::Num(Num::Int(n)) => Ok(Self::NumInt(n.as_ref().clone())),
            Value::Num(Num::Rat(r)) => {
                if r.denom() == &BigInt::from(1) {
                    Ok(Self::NumInt(r.numer().clone()))
                } else {
                    Ok(Self::NumRat(r.numer().clone(), r.denom().clone()))
                }
            }
            Value::Text(text) => Ok(Self::Text(text.clone())),
            Value::Bytes(bytes) => Ok(Self::Bytes(bytes.clone())),
            Value::Tuple(items) => {
                let items = items
                    .iter()
                    .map(|item| Self::from_value(item, visiting))
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                Ok(Self::Tuple(items.into()))
            }
            Value::Variant(inst) => {
                let key = variant_key_from_value(inst, visiting)?;
                Ok(Self::Variant(Arc::new(key)))
            }
            Value::Struct(inst) if is_variant_case_def(&inst.def) => {
                let key = case_struct_key_from_value(inst, visiting)?;
                Ok(Self::Variant(Arc::new(key)))
            }
            other => Err(format!("unhashable type: {}", other.type_name())),
        }
    }

    fn to_value(&self) -> Value {
        match self {
            Self::None => Value::None,
            Self::Bool(flag) => Value::Bool(*flag),
            Self::NumInt(n) => match n.to_i64() {
                Some(i) => Value::Num(Num::Small(i)),
                None => Value::Num(Num::from_bigint(n.clone())),
            },
            Self::NumRat(n, d) => {
                Value::Num(Num::from_rational(BigRational::new(n.clone(), d.clone())))
            }
            Self::Text(text) => Value::Text(text.clone()),
            Self::Bytes(bytes) => Value::Bytes(bytes.clone()),
            Self::Tuple(items) => {
                Value::Tuple(items.iter().map(Self::to_value).collect::<Vec<_>>().into())
            }
            Self::Variant(key) => variant_key_to_value(key),
            Self::TypeRef(name) => Value::TypeRef(name.clone()),
            Self::TypeSpec(name, args) => Value::TypeSpec(TypeSpecData::new(
                name.clone(),
                args.iter().map(Self::to_value).collect(),
            )),
        }
    }
}

pub(super) fn key_display(k: &ValueKey) -> String {
    match k {
        ValueKey::Bool(b) => b.to_string(),
        ValueKey::NumInt(n) => n.to_string(),
        ValueKey::NumRat(n, d) => format!("{n}/{d}"),
        ValueKey::Text(s) => format!("\"{s}\""),
        ValueKey::Variant(key) => variant_key_to_value(key).display_string(),
    }
}

#[must_use]
pub fn variant_key_to_value(key: &VariantKey) -> Value {
    match &key.kind {
        VariantKeyKind::CaseStruct {
            def,
            generic_args,
            fields,
        } => Value::Struct(Arc::new(StructInstance {
            def: def.clone(),
            slots: SyncCell::new(fields.iter().map(VariantFieldKey::to_value).collect()),
            generic_args: generic_args.iter().map(VariantFieldKey::to_value).collect(),
        })),
        VariantKeyKind::Wrapped {
            inst_name,
            def,
            case_idx,
            generic_args,
            payload,
        } => Value::Variant(Arc::new(VariantInstance {
            inst_name: inst_name.clone(),
            def: def.clone(),
            generic_args: generic_args.iter().map(VariantFieldKey::to_value).collect(),
            case_idx: *case_idx,
            payload: match payload {
                VariantPayloadKey::Case {
                    case_def,
                    generic_args,
                    fields,
                } => Value::Struct(Arc::new(StructInstance {
                    def: case_def.clone(),
                    slots: SyncCell::new(fields.iter().map(VariantFieldKey::to_value).collect()),
                    generic_args: generic_args.iter().map(VariantFieldKey::to_value).collect(),
                })),
                VariantPayloadKey::Value(value) => value.to_value(),
            },
        })),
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
