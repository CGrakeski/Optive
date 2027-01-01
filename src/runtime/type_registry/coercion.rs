//! 原始类型的构造与转换：错误文案、`T.(x)` 转换、数字文本解析与容器构造。

use std::sync::Arc;

use crate::Result;
use crate::error::RuntimeError;
use crate::shared::Shared;
use crate::value::{DictMap, IteratorState, Num, Value, ValueKey};
use crate::vm::Vm;

use super::names;

#[must_use]
pub fn type_ctor_error(type_name: &str, src: &Value) -> RuntimeError {
    RuntimeError::type_err(format!(
        "cannot construct {type_name} from {}; use {type_name}.(value) for type conversion",
        src.type_name()
    ))
}

#[must_use]
pub fn type_convert_error(type_name: &str, src: &Value) -> RuntimeError {
    RuntimeError::type_err(format!("cannot convert {} to {type_name}", src.type_name()))
}

#[must_use]
pub fn type_ctor_arity_error(type_name: &str, expected: &str, got: usize) -> RuntimeError {
    RuntimeError::type_err(format!("{type_name}() {expected}, got {got}"))
}

/// 同类型拷贝：`Type(obj)` 不是跨类型转换（转换用 `Type.(obj)`）。
fn ctor_same(type_name: &str, arg: &Value) -> Result<Value> {
    let ok = match type_name {
        names::TEXT => matches!(arg, Value::Text(_)),
        names::NUM => matches!(arg, Value::Num(_)),
        names::BOOL => matches!(arg, Value::Bool(_)),
        names::LIST => matches!(arg, Value::List(_)),
        names::BYTES => matches!(arg, Value::Bytes(_)),
        _ => false,
    };
    if ok {
        Ok(arg.clone())
    } else {
        Err(type_ctor_error(type_name, arg))
    }
}

/// 构造原始类型值：`type(args)` — 非类型转换。
pub fn call_primitive_ctor(
    vm: &mut Vm,
    type_name: &str,
    args: Vec<Value>,
    kwargs: DictMap,
) -> Option<Result<Value>> {
    match type_name {
        names::DEQUE => Some(super::containers::construct_deque_value(vm, args, kwargs)),
        names::HEAP => Some(super::containers::construct_heap_value(vm, args, kwargs)),
        names::TEXT if args.len() == 1 => Some(ctor_same(names::TEXT, &args[0])),
        names::NUM if args.len() == 1 => Some(ctor_same(names::NUM, &args[0])),
        names::BOOL if args.len() == 1 => Some(ctor_same(names::BOOL, &args[0])),
        names::LIST if args.is_empty() => Some(Ok(Value::List(Shared::new(Vec::new())))),
        names::LIST if args.len() == 1 => Some(ctor_same(names::LIST, &args[0])),
        names::DICT if args.len().is_multiple_of(2) => Some(construct_dict_kv(args)),
        names::DICT => Some(Err(type_ctor_arity_error(
            names::DICT,
            "requires an even number of alternating key, value arguments",
            args.len(),
        ))),
        names::SET if args.is_empty() => {
            Some(Ok(Value::Set(Shared::new(crate::value::SetMap::new()))))
        }
        names::SET => Some(construct_set(args)),
        names::TUPLE => Some(Ok(Value::Tuple(args.into()))),
        names::BYTES if args.is_empty() => Some(Ok(Value::Bytes(Arc::new(Vec::new())))),
        names::BYTES if args.len() == 1 => Some(ctor_same(names::BYTES, &args[0])),
        names::ITERATOR if args.len() == 1 => {
            // 无构造：已是 iterator 也必须走 iterator.(x)
            Some(Err(type_ctor_error(names::ITERATOR, &args[0])))
        }
        names::ITERATOR => Some(Err(type_ctor_arity_error(
            names::ITERATOR,
            "is not constructed with (); use iterator.(value) to convert",
            args.len(),
        ))),
        "Channel" | "channel" => Some(crate::concurrency::construct_channel(&args)),
        "Stream" => Some(crate::concurrency::construct_stream(&args)),
        "Mutex" | "mutex" => Some(crate::concurrency::construct_mutex(&args)),
        "RWMutex" | "RwLock" => Some(crate::concurrency::construct_rwmutex(&args)),
        "WaitGroup" => Some(crate::concurrency::construct_waitgroup(&args)),
        "Semaphore" => Some(crate::concurrency::construct_semaphore(&args)),
        "Once" => Some(crate::concurrency::construct_once(&args)),
        "Barrier" => Some(crate::concurrency::construct_barrier(&args)),
        "Cond" => Some(crate::concurrency::construct_cond(&args)),
        "Atomic" => Some(crate::concurrency::construct_atomic(&args)),
        names::TYPE if args.len() == 1 => Some(Ok(Value::type_ref(args[0].type_name()))),
        names::TYPE => Some(Err(type_ctor_arity_error(
            names::TYPE,
            "expects 1 argument",
            args.len(),
        ))),
        _ => None,
    }
}

/// 将值转为原始类型：`T.(x)` / `convert(T, x)`。
pub fn call_primitive_convert(
    vm: &mut Vm,
    type_name: &str,
    value: &Value,
) -> Option<Result<Value>> {
    match type_name {
        names::TEXT => Some(Ok(Value::Text(value.print_string()))),
        names::NUM => Some(coerce_to_num(value, type_convert_error)),
        names::BOOL => Some(Ok(Value::Bool(value.is_truthy()))),
        names::LIST => Some(convert_to_list(vm, value)),
        names::SET => Some(convert_to_set(vm, value)),
        names::TUPLE => Some(convert_to_tuple(vm, value)),
        names::BYTES => Some(convert_to_bytes(value)),
        names::DEQUE => Some(super::containers::new_deque_from_iterable(vm, value)),
        names::HEAP => Some(super::containers::new_heap_from_iterable(vm, value)),
        names::ITERATOR => Some(convert_to_iterator(vm, value)),
        names::PTR => Some(convert_to_ptr(value)),
        n if crate::sized::SizedNum::ALL_NAMES.contains(&n) => Some(convert_to_sized(n, value)),
        n if crate::c_types::lookup_c_type(n).is_some() => Some(convert_to_c_type(n, value)),
        _ => None,
    }
}

fn convert_to_ptr(value: &Value) -> Result<Value> {
    match value {
        Value::Ptr(p) => Ok(Value::Ptr(*p)),
        Value::Sized(crate::sized::SizedNum::Usize(u)) => Ok(Value::Ptr(*u)),
        Value::Sized(crate::sized::SizedNum::Isize(i)) => Ok(Value::Ptr(*i as usize)),
        Value::Num(n) => {
            let i = n
                .to_i64()
                .ok_or_else(|| type_convert_error(names::PTR, value))?;
            Ok(Value::Ptr(i as usize))
        }
        other => Err(type_convert_error(names::PTR, other)),
    }
}

fn convert_to_sized(type_name: &str, value: &Value) -> Result<Value> {
    use crate::sized::SizedNum;
    if let Value::Sized(s) = value
        && s.type_name() == type_name
    {
        return Ok(Value::Sized(*s));
    }
    let make_int = |bits: u32, signed: bool| -> Result<Value> {
        let n = match value {
            Value::Num(n) => n
                .to_i64()
                .ok_or_else(|| type_convert_error(type_name, value))?,
            Value::Sized(s) => s
                .to_i64()
                .ok_or_else(|| type_convert_error(type_name, value))?,
            Value::Bool(b) => i64::from(*b),
            Value::Ptr(p) => *p as i64,
            other => return Err(type_convert_error(type_name, other)),
        };
        // 禁止静默截断（implicit / Type.(v) 窄化须落在目标范围）。
        if signed {
            let (min, max) = match bits {
                8 => (i64::from(i8::MIN), i64::from(i8::MAX)),
                16 => (i64::from(i16::MIN), i64::from(i16::MAX)),
                32 => (i64::from(i32::MIN), i64::from(i32::MAX)),
                64 => (i64::MIN, i64::MAX),
                _ => return Err(type_convert_error(type_name, value)),
            };
            if n < min || n > max {
                return Err(RuntimeError::value_err(format!(
                    "cannot convert {n} to {type_name}: out of range [{min}, {max}]"
                )));
            }
        } else {
            if n < 0 {
                return Err(RuntimeError::value_err(format!(
                    "cannot convert {n} to {type_name}: negative value"
                )));
            }
            let max = match bits {
                8 => i64::from(u8::MAX),
                16 => i64::from(u16::MAX),
                32 => i64::from(u32::MAX),
                64 => i64::MAX, // 更大的无符号整数需走 BigInt 路径；此处 to_i64 已受限
                _ => return Err(type_convert_error(type_name, value)),
            };
            if bits < 64 && n > max {
                return Err(RuntimeError::value_err(format!(
                    "cannot convert {n} to {type_name}: out of range [0, {max}]"
                )));
            }
        }
        Ok(Value::Sized(match (bits, signed) {
            (8, true) => SizedNum::I8(n as i8),
            (8, false) => SizedNum::U8(n as u8),
            (16, true) => SizedNum::I16(n as i16),
            (16, false) => SizedNum::U16(n as u16),
            (32, true) => SizedNum::I32(n as i32),
            (32, false) => SizedNum::U32(n as u32),
            (64, true) => SizedNum::I64(n),
            (64, false) => SizedNum::U64(n as u64),
            _ => return Err(type_convert_error(type_name, value)),
        }))
    };
    match type_name {
        names::I8 => make_int(8, true),
        names::U8 => make_int(8, false),
        names::I16 => make_int(16, true),
        names::U16 => make_int(16, false),
        names::I32 => make_int(32, true),
        names::U32 => make_int(32, false),
        names::I64 => make_int(64, true),
        names::U64 => make_int(64, false),
        names::ISIZE => {
            let n = match value {
                Value::Num(n) => n
                    .to_i64()
                    .ok_or_else(|| type_convert_error(type_name, value))?,
                Value::Sized(s) => s
                    .to_i64()
                    .ok_or_else(|| type_convert_error(type_name, value))?,
                Value::Ptr(p) => *p as i64,
                other => return Err(type_convert_error(type_name, other)),
            };
            Ok(Value::Sized(SizedNum::Isize(n as isize)))
        }
        names::USIZE => {
            let n = match value {
                Value::Num(n) => n
                    .to_i64()
                    .ok_or_else(|| type_convert_error(type_name, value))?
                    as u64,
                Value::Sized(s) => s.to_f64() as u64,
                Value::Ptr(p) => *p as u64,
                other => return Err(type_convert_error(type_name, other)),
            };
            Ok(Value::Sized(SizedNum::Usize(n as usize)))
        }
        names::F32 => {
            let f = match value {
                Value::Num(n) => n.to_f64_checked()?,
                Value::Sized(s) => s.to_f64(),
                other => return Err(type_convert_error(type_name, other)),
            };
            Ok(Value::Sized(SizedNum::F32(f as f32)))
        }
        names::F64 => {
            let f = match value {
                Value::Num(n) => n.to_f64_checked()?,
                Value::Sized(s) => s.to_f64(),
                other => return Err(type_convert_error(type_name, other)),
            };
            Ok(Value::Sized(SizedNum::F64(f)))
        }
        _ => Err(type_convert_error(type_name, value)),
    }
}

fn convert_to_c_type(type_name: &str, value: &Value) -> Result<Value> {
    let abi = crate::ffi::AbiType::from_type_name(type_name)?;
    // 转到对应语言定宽类型
    let lang = match abi {
        crate::ffi::AbiType::Void => return Ok(Value::None),
        crate::ffi::AbiType::Bool => names::BOOL,
        crate::ffi::AbiType::I8 => names::I8,
        crate::ffi::AbiType::U8 => names::U8,
        crate::ffi::AbiType::I16 => names::I16,
        crate::ffi::AbiType::U16 => names::U16,
        crate::ffi::AbiType::I32 => names::I32,
        crate::ffi::AbiType::U32 => names::U32,
        crate::ffi::AbiType::I64 => names::I64,
        crate::ffi::AbiType::U64 => names::U64,
        crate::ffi::AbiType::Isize => names::ISIZE,
        crate::ffi::AbiType::Usize => names::USIZE,
        crate::ffi::AbiType::F32 => names::F32,
        crate::ffi::AbiType::F64 => names::F64,
        crate::ffi::AbiType::Pointer
        | crate::ffi::AbiType::CharPtr
        | crate::ffi::AbiType::WCharPtr => names::PTR,
        crate::ffi::AbiType::CStruct { .. } => {
            return Err(crate::error::RuntimeError::type_err(
                "cannot convert to C struct type by name; construct the struct",
            ));
        }
    };
    if lang == names::BOOL {
        return Ok(Value::Bool(value.is_truthy()));
    }
    if lang == names::PTR {
        return convert_to_ptr(value);
    }
    convert_to_sized(lang, value)
}

fn construct_dict_kv(args: Vec<Value>) -> Result<Value> {
    let mut map = DictMap::new();
    let mut i = 0;
    while i < args.len() {
        let key = ValueKey::from_value(&args[i])?;
        map.insert(key, args[i + 1].clone());
        i += 2;
    }
    Ok(Value::Dict(Shared::new(map)))
}

fn construct_set(args: Vec<Value>) -> Result<Value> {
    let mut set = crate::value::SetMap::new();
    for arg in args {
        set.insert(ValueKey::from_value(&arg)?);
    }
    Ok(Value::Set(Shared::new(set)))
}

fn bytes_from_int_list(lst: &Shared<Vec<Value>>) -> Result<Value> {
    let mut out = Vec::new();
    for item in lst.borrow().iter() {
        match item {
            Value::Num(n) => {
                let v = n
                    .to_i64()
                    .ok_or_else(|| RuntimeError::type_err("byte value out of range"))?;
                if !(0..=255).contains(&v) {
                    return Err(RuntimeError::type_err("byte value out of range 0..255"));
                }
                out.push(v as u8);
            }
            other => {
                return Err(type_convert_error(names::BYTES, other));
            }
        }
    }
    Ok(Value::Bytes(Arc::new(out)))
}

fn convert_to_list(vm: &mut Vm, arg: &Value) -> Result<Value> {
    match arg {
        Value::Iterator(it) => {
            let mut out = Vec::new();
            while let Some(item) = vm.advance_iterator(it)? {
                out.push(item);
            }
            Ok(Value::List(Shared::new(out)))
        }
        Value::List(lst) => Ok(Value::List(lst.clone())),
        Value::Tuple(t) => Ok(Value::List(Shared::new(t.to_vec()))),
        Value::Set(s) => {
            let items: Vec<Value> = s
                .borrow()
                .iter()
                .map(crate::value::value_key_to_value)
                .collect();
            Ok(Value::List(Shared::new(items)))
        }
        Value::Deque(d) => Ok(Value::List(Shared::new(
            super::containers::deque_to_vec(d),
        ))),
        Value::Heap(h) => Ok(Value::List(Shared::new(h.borrow().sorted_values()))),
        other => Err(type_convert_error(names::LIST, other)),
    }
}

fn convert_to_set(vm: &mut Vm, arg: &Value) -> Result<Value> {
    match arg {
        Value::Set(s) => Ok(Value::Set(s.clone())),
        Value::List(lst) => {
            let mut set = crate::value::SetMap::new();
            for item in lst.borrow().iter() {
                set.insert(ValueKey::from_value(item)?);
            }
            Ok(Value::Set(Shared::new(set)))
        }
        Value::Tuple(t) => {
            let mut set = crate::value::SetMap::new();
            for item in t.iter() {
                set.insert(ValueKey::from_value(item)?);
            }
            Ok(Value::Set(Shared::new(set)))
        }
        Value::Iterator(it) => {
            let mut set = crate::value::SetMap::new();
            while let Some(item) = vm.advance_iterator(it)? {
                set.insert(ValueKey::from_value(&item)?);
            }
            Ok(Value::Set(Shared::new(set)))
        }
        Value::Deque(_) | Value::Heap(_) => {
            let mut set = crate::value::SetMap::new();
            for item in iterable_items(vm, arg)? {
                set.insert(ValueKey::from_value(&item)?);
            }
            Ok(Value::Set(Shared::new(set)))
        }
        other => Err(type_convert_error(names::SET, other)),
    }
}

fn convert_to_tuple(vm: &mut Vm, arg: &Value) -> Result<Value> {
    match arg {
        Value::Tuple(t) => Ok(Value::Tuple(t.clone())),
        Value::List(lst) => Ok(Value::Tuple(lst.borrow().clone().into())),
        Value::Set(s) => {
            let items: Vec<Value> = s
                .borrow()
                .iter()
                .map(crate::value::value_key_to_value)
                .collect();
            Ok(Value::Tuple(items.into()))
        }
        Value::Iterator(it) => {
            let mut out = Vec::new();
            while let Some(item) = vm.advance_iterator(it)? {
                out.push(item);
            }
            Ok(Value::Tuple(out.into()))
        }
        Value::Deque(_) | Value::Heap(_) => {
            Ok(Value::Tuple(iterable_items(vm, arg)?.into()))
        }
        other => Err(type_convert_error(names::TUPLE, other)),
    }
}

fn convert_to_bytes(arg: &Value) -> Result<Value> {
    match arg {
        Value::Bytes(b) => Ok(Value::Bytes(b.clone())),
        Value::Text(s) => Ok(Value::Bytes(Arc::new(s.as_bytes().to_vec()))),
        Value::List(lst) => bytes_from_int_list(lst),
        other => Err(type_convert_error(names::BYTES, other)),
    }
}

fn convert_to_iterator(vm: &mut Vm, arg: &Value) -> Result<Value> {
    match arg {
        Value::List(lst) => Ok(IteratorState::from_list(lst.borrow().clone()).into_value()),
        Value::Tuple(t) => Ok(IteratorState::from_list(t.to_vec()).into_value()),
        Value::Set(s) => {
            let items: Vec<Value> = s
                .borrow()
                .iter()
                .map(crate::value::value_key_to_value)
                .collect();
            Ok(IteratorState::from_list(items).into_value())
        }
        Value::Iterator(it) => Ok(Value::Iterator(it.clone())),
        Value::Deque(_) | Value::Heap(_) => {
            Ok(IteratorState::from_list(iterable_items(vm, arg)?).into_value())
        }
        other => Err(type_convert_error(names::ITERATOR, other)),
    }
}

fn iterable_items(vm: &mut Vm, value: &Value) -> Result<Vec<Value>> {
    match value {
        Value::Deque(d) => Ok(super::containers::deque_to_vec(d)),
        Value::Heap(h) => Ok(h.borrow().sorted_values()),
        other => {
            let it = vm.to_iterator_shared(other)?;
            let mut out = Vec::new();
            while let Some(item) = vm.advance_iterator(&it)? {
                out.push(item);
            }
            Ok(out)
        }
    }
}

fn coerce_to_num(arg: &Value, on_mismatch: fn(&str, &Value) -> RuntimeError) -> Result<Value> {
    match arg {
        Value::Num(n) => Ok(Value::Num(n.clone())),
        Value::Sized(s) => {
            if let Some(i) = s.to_i64() {
                Ok(Value::Num(Num::Small(i)))
            } else {
                let f = s.to_f64();
                num_rational::BigRational::from_float(f)
                    .map(|r| Value::Num(Num::from_rational(r)))
                    .ok_or_else(|| RuntimeError::value_err("non-finite floating-point result"))
            }
        }
        Value::Text(s) => {
            // 统一走 `from_literal`：它同时支持整数、分数（`1/3`）、小数与科学计数，
            // 非法输入统一报同一种 ValueError，避免按字面形状分叉。
            let invalid = || RuntimeError::value_err(format!("invalid number literal: {s}"));
            Ok(Value::Num(Num::from_literal(s).map_err(|_| invalid())?))
        }
        Value::Bool(b) => Ok(Value::Num(Num::Small(i64::from(*b)))),
        other => Err(on_mismatch(names::NUM, other)),
    }
}
