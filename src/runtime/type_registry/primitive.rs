//! 原始类型名称（单一来源）、协议方法判定与原始类型方法表的安装/同步。
//!
//! `primitive_method_table()` 是唯一来源：`install_primitive_methods` 安装它，
//! `protocol_has_method` 也查询同一份 `OnceLock` 构造结果。

use std::sync::{Arc, OnceLock};

use rustc_hash::{FxHashMap, FxHashSet};

use crate::Result;
use crate::error::RuntimeError;
use crate::shared::Shared;
use crate::value::{BuiltinFn, DictMap, Num, Value, ValueKey};
use crate::vm::Vm;

use super::magic::{
    percent_format, primitive_len_of, value_add, value_bitand, value_bitor, value_bitxor,
    value_div, value_lshift, value_mod, value_mul, value_pow, value_rshift, value_sub,
};

/// 核心原始类型名（单一来源）。
pub mod names {
    pub const NONE: &str = "nonetype";
    pub const BOOL: &str = "bool";
    pub const NUM: &str = "num";
    pub const TEXT: &str = "text";
    pub const LIST: &str = "list";
    pub const DICT: &str = "dict";
    pub const SET: &str = "set";
    pub const TUPLE: &str = "tuple";
    pub const BYTES: &str = "bytes";
    pub const DEQUE: &str = "deque";
    pub const HEAP: &str = "heap";
    pub const ITERATOR: &str = "iterator";
    pub const TYPE: &str = "type";
    pub const I8: &str = "i8";
    pub const U8: &str = "u8";
    pub const I16: &str = "i16";
    pub const U16: &str = "u16";
    pub const I32: &str = "i32";
    pub const U32: &str = "u32";
    pub const I64: &str = "i64";
    pub const U64: &str = "u64";
    pub const ISIZE: &str = "isize";
    pub const USIZE: &str = "usize";
    pub const F32: &str = "f32";
    pub const F64: &str = "f64";
    pub const PTR: &str = "ptr";

    pub const ALL_PRIMITIVES: &[&str] = &[
        NUM, TEXT, BOOL, NONE, LIST, DICT, SET, TUPLE, BYTES, DEQUE, HEAP, ITERATOR, I8, U8, I16,
        U16, I32, U32, I64, U64, ISIZE, USIZE, F32, F64, PTR,
    ];
}

/// 启动时公开到全局作用域的核心类型名（单一来源）。
pub const CORE_GLOBAL_TYPE_NAMES: &[&str] = &[
    names::TEXT,
    names::NUM,
    names::BOOL,
    names::LIST,
    names::DICT,
    names::SET,
    names::TUPLE,
    names::BYTES,
    names::DEQUE,
    names::HEAP,
    names::ITERATOR,
    names::NONE,
    names::TYPE,
    "AST",
    "Frame",
    "Traceback",
    names::PTR,
    names::I8,
    names::U8,
    names::I16,
    names::U16,
    names::I32,
    names::U32,
    names::I64,
    names::U64,
    names::ISIZE,
    names::USIZE,
    names::F32,
    names::F64,
    "Channel",
    "Stream",
    "Mutex",
    "RWMutex",
    "RwLock",
    "WaitGroup",
    "Semaphore",
    "Once",
    "Barrier",
    "Cond",
    "Atomic",
    "Union",
    "Maybe",
    "Never",
    "Literal",
    "Callable",
    "Tuple",
    "Covariant",
    "Contravariant",
    "Invariant",
    "function",
];

/// 所有运行时公开全局类型名，包括异常类型。
pub fn global_type_names() -> impl Iterator<Item = &'static str> {
    CORE_GLOBAL_TYPE_NAMES.iter().copied().chain(
        crate::error::ExceptionKind::ALL
            .iter()
            .map(|kind| kind.type_name()),
    )
}

/// 运行时值标签 → 原始类型名（供方法 / magic 查找）。
#[must_use]
pub const fn value_primitive_type(val: &Value) -> Option<&'static str> {
    match val {
        Value::None => Some(names::NONE),
        Value::Bool(_) => Some(names::BOOL),
        Value::Num(_) => Some(names::NUM),
        Value::Sized(s) => Some(s.type_name()),
        Value::Ptr(_) => Some(names::PTR),
        Value::Text(_) => Some(names::TEXT),
        Value::List(_) => Some(names::LIST),
        Value::Dict(_) => Some(names::DICT),
        Value::Set(_) => Some(names::SET),
        Value::Tuple(_) => Some(names::TUPLE),
        Value::Bytes(_) => Some(names::BYTES),
        Value::Deque(_) => Some(names::DEQUE),
        Value::Heap(_) => Some(names::HEAP),
        Value::Iterator(_) => Some(names::ITERATOR),
        _ => None,
    }
}

#[must_use]
pub fn is_registered_primitive(name: &str) -> bool {
    names::ALL_PRIMITIVES.contains(&name)
}

#[must_use]
pub fn is_builtin_base(name: &str) -> bool {
    is_registered_primitive(name)
}

#[must_use]
pub fn protocol_has_method(type_name: &str, method: &str) -> bool {
    primitive_method_table()
        .get(type_name)
        .is_some_and(|methods| methods.contains_key(method))
}

type PrimitiveMethodTable = FxHashMap<String, FxHashMap<String, BuiltinFn>>;

/// 原始类型方法表的唯一来源：运行时安装与协议判定共用同一份构造结果。
fn primitive_method_table() -> &'static PrimitiveMethodTable {
    static TABLE: OnceLock<PrimitiveMethodTable> = OnceLock::new();
    TABLE.get_or_init(build_primitive_methods)
}

pub(super) fn install_primitive_methods(vm: &mut Vm) {
    vm.primitive_methods = primitive_method_table().clone();
}

fn build_primitive_methods() -> PrimitiveMethodTable {
    fn bin_magic(
        method: &'static str,
        reversed: bool,
        op: fn(&Value, &Value) -> Result<Value>,
    ) -> BuiltinFn {
        Arc::new(move |_vm, args| {
            if args.len() != 2 {
                return Err(RuntimeError::type_err(format!(
                    "{method} requires 2 arguments"
                )));
            }
            if reversed {
                op(&args[1], &args[0])
            } else {
                op(&args[0], &args[1])
            }
        })
    }

    let mut methods: PrimitiveMethodTable = FxHashMap::default();

    let mut num_methods = FxHashMap::default();
    num_methods.insert("__add__".into(), bin_magic("__add__", false, value_add));
    num_methods.insert("__radd__".into(), bin_magic("__radd__", true, value_add));
    num_methods.insert("__sub__".into(), bin_magic("__sub__", false, value_sub));
    num_methods.insert("__rsub__".into(), bin_magic("__rsub__", true, value_sub));
    num_methods.insert("__mul__".into(), bin_magic("__mul__", false, value_mul));
    num_methods.insert("__rmul__".into(), bin_magic("__rmul__", true, value_mul));
    num_methods.insert("__div__".into(), bin_magic("__div__", false, value_div));
    num_methods.insert("__rdiv__".into(), bin_magic("__rdiv__", true, value_div));
    num_methods.insert("__mod__".into(), bin_magic("__mod__", false, value_mod));
    num_methods.insert("__rmod__".into(), bin_magic("__rmod__", true, value_mod));
    num_methods.insert("__pow__".into(), bin_magic("__pow__", false, value_pow));
    num_methods.insert("__rpow__".into(), bin_magic("__rpow__", true, value_pow));
    num_methods.insert("__and__".into(), bin_magic("__and__", false, value_bitand));
    num_methods.insert("__rand__".into(), bin_magic("__rand__", true, value_bitand));
    num_methods.insert("__or__".into(), bin_magic("__or__", false, value_bitor));
    num_methods.insert("__ror__".into(), bin_magic("__ror__", true, value_bitor));
    num_methods.insert("__xor__".into(), bin_magic("__xor__", false, value_bitxor));
    num_methods.insert("__rxor__".into(), bin_magic("__rxor__", true, value_bitxor));
    num_methods.insert(
        "__lshift__".into(),
        bin_magic("__lshift__", false, value_lshift),
    );
    num_methods.insert(
        "__rlshift__".into(),
        bin_magic("__rlshift__", true, value_lshift),
    );
    num_methods.insert(
        "__rshift__".into(),
        bin_magic("__rshift__", false, value_rshift),
    );
    num_methods.insert(
        "__rrshift__".into(),
        bin_magic("__rrshift__", true, value_rshift),
    );
    num_methods.insert(
        "__neg__".into(),
        Arc::new(|_vm, args| {
            if args.len() != 1 {
                return Err(RuntimeError::type_err("__neg__ requires 1 argument"));
            }
            args[0].neg()
        }),
    );
    num_methods.insert(
        "__invert__".into(),
        Arc::new(|_vm, args| {
            if args.len() != 1 {
                return Err(RuntimeError::type_err("__invert__ requires 1 argument"));
            }
            args[0].invert()
        }),
    );

    let mut text_methods = FxHashMap::default();
    text_methods.insert("__add__".into(), bin_magic("__add__", false, value_add));
    text_methods.insert("__radd__".into(), bin_magic("__radd__", true, value_add));
    text_methods.insert(
        "__mod__".into(),
        Arc::new(|_vm, args| {
            if args.len() != 2 {
                return Err(RuntimeError::type_err("__mod__ requires 2 arguments"));
            }
            match (&args[0], &args[1]) {
                (Value::Text(fmt), rhs) => Ok(Value::Text(percent_format(fmt, rhs)?)),
                _ => Err(RuntimeError::type_err("text % expects (text, value)")),
            }
        }),
    );
    text_methods.insert(
        "__mul__".into(),
        Arc::new(|_vm, args| {
            if args.len() != 2 {
                return Err(RuntimeError::type_err("__mul__ requires 2 arguments"));
            }
            match (&args[0], &args[1]) {
                (Value::Text(s), Value::Num(n)) => {
                    let count = n
                        .to_i64()
                        .ok_or_else(|| RuntimeError::value_err("bad repeat count"))?;
                    if count < 0 {
                        return Err(RuntimeError::value_err("negative repeat count"));
                    }
                    Ok(Value::Text(s.repeat(count as usize)))
                }
                _ => Err(RuntimeError::type_err("text * expects (text, num)")),
            }
        }),
    );
    text_methods.insert(
        "__rmul__".into(),
        Arc::new(|_vm, args| {
            if args.len() != 2 {
                return Err(RuntimeError::type_err("__rmul__ requires 2 arguments"));
            }
            match (&args[1], &args[0]) {
                (Value::Text(s), Value::Num(n)) => {
                    let count = n
                        .to_i64()
                        .ok_or_else(|| RuntimeError::value_err("bad repeat count"))?;
                    if count < 0 {
                        return Err(RuntimeError::value_err("negative repeat count"));
                    }
                    Ok(Value::Text(s.repeat(count as usize)))
                }
                _ => Err(RuntimeError::type_err("text * expects (num, text)")),
            }
        }),
    );

    let len_magic: BuiltinFn = Arc::new(|_vm, args| {
        if args.len() != 1 {
            return Err(RuntimeError::type_err("__len__ requires 1 argument"));
        }
        primitive_len_of(&args[0])
    });
    text_methods.insert("__len__".into(), len_magic.clone());

    let mut list_methods = FxHashMap::default();
    list_methods.insert("__len__".into(), len_magic.clone());
    let mut dict_methods = FxHashMap::default();
    dict_methods.insert("__len__".into(), len_magic.clone());
    let mut set_methods = FxHashMap::default();
    set_methods.insert("__len__".into(), len_magic.clone());
    let mut tuple_methods = FxHashMap::default();
    tuple_methods.insert("__len__".into(), len_magic.clone());
    let mut bytes_methods = FxHashMap::default();
    bytes_methods.insert("__len__".into(), len_magic.clone());
    let mut deque_methods = FxHashMap::default();
    deque_methods.insert("__len__".into(), len_magic.clone());
    let mut heap_methods = FxHashMap::default();
    heap_methods.insert("__len__".into(), len_magic);

    methods.insert(names::NUM.into(), num_methods);
    methods.insert(names::TEXT.into(), text_methods);
    methods.insert(names::LIST.into(), list_methods);
    methods.insert(names::DICT.into(), dict_methods);
    methods.insert(names::SET.into(), set_methods);
    methods.insert(names::TUPLE.into(), tuple_methods);
    methods.insert(names::BYTES.into(), bytes_methods);
    methods.insert(names::DEQUE.into(), deque_methods);
    methods.insert(names::HEAP.into(), heap_methods);
    methods
}

pub fn get_text_method(text: &str, field: &str) -> Result<Value> {
    let text = text.to_string();
    match field {
        "upper" => Ok(Value::builtin(field, move |_vm, _args| {
            Ok(Value::Text(text.to_uppercase()))
        })),
        "lower" => Ok(Value::builtin(field, move |_vm, _args| {
            Ok(Value::Text(text.to_lowercase()))
        })),
        "strip" => Ok(Value::builtin(field, move |_vm, _args| {
            Ok(Value::Text(text.trim().to_string()))
        })),
        "split" => Ok(Value::builtin(field, move |_vm, args| {
            let sep = if args.is_empty() {
                " ".to_string()
            } else {
                match &args[0] {
                    Value::Text(t) => t.clone(),
                    _ => return Err(RuntimeError::type_err("split separator must be text")),
                }
            };
            let parts: Vec<Value> = text
                .split(&sep)
                .map(|p| Value::Text(p.to_string()))
                .collect();
            Ok(Value::List(Shared::new(parts)))
        })),
        "contains" => Ok(Value::builtin(field, move |_vm, args| {
            if args.len() != 1 {
                return Err(RuntimeError::type_err("contains requires 1 argument"));
            }
            let needle = args[0].print_string();
            Ok(Value::Bool(text.contains(&needle)))
        })),
        _ => Err(RuntimeError::attr_err(format!(
            "text has no method {field}"
        ))),
    }
}

pub fn get_list_method(list: &Shared<Vec<Value>>, field: &str) -> Result<Value> {
    match field {
        "append" => {
            let owned = list.clone();
            Ok(Value::builtin(field, move |vm, args| {
                if args.len() != 1 {
                    return Err(RuntimeError::type_err("append requires 1 argument"));
                }
                vm.check_list_element_write(&owned, &args[0])?;
                owned.borrow_mut().push(args[0].clone());
                Ok(Value::None)
            }))
        }
        "extend" => {
            let owned = list.clone();
            Ok(Value::builtin(field, move |vm, args| {
                if args.len() != 1 {
                    return Err(RuntimeError::type_err("extend requires 1 argument"));
                }
                let state_rc = vm.to_iterator_shared(&args[0])?;
                let mut pending = Vec::new();
                while let Some(v) = vm.advance_iterator(&state_rc)? {
                    vm.check_list_element_write(&owned, &v)?;
                    pending.push(v);
                }
                owned.borrow_mut().extend(pending);
                Ok(Value::None)
            }))
        }
        "pop" => {
            let owned = list.clone();
            Ok(Value::builtin(field, move |_vm, args| {
                let mut items = owned.borrow_mut();
                if items.is_empty() {
                    return Err(RuntimeError::index_err("pop from empty list"));
                }
                let idx = if args.is_empty() {
                    items.len() - 1
                } else {
                    match &args[0] {
                        Value::Num(Num::Small(n)) => {
                            let i = *n as isize;
                            if i < 0 {
                                (items.len() as isize + i) as usize
                            } else {
                                i as usize
                            }
                        }
                        Value::Num(Num::Int(n)) => {
                            let i: isize = n
                                .as_ref()
                                .try_into()
                                .map_err(|_| RuntimeError::index_err("pop index out of range"))?;
                            if i < 0 {
                                (items.len() as isize + i) as usize
                            } else {
                                i as usize
                            }
                        }
                        _ => return Err(RuntimeError::type_err("pop index must be integer")),
                    }
                };
                if idx >= items.len() {
                    return Err(RuntimeError::index_err("pop index out of range"));
                }
                Ok(items.remove(idx))
            }))
        }
        _ => Err(RuntimeError::attr_err(format!(
            "list has no method {field}"
        ))),
    }
}

pub fn get_dict_method(dict: &Shared<DictMap>, field: &str) -> Result<Value> {
    match field {
        "get" => {
            let d = dict.clone();
            Ok(Value::builtin(field, move |_vm, args| {
                if args.is_empty() || args.len() > 2 {
                    return Err(RuntimeError::type_err("get requires 1 or 2 arguments"));
                }
                let key = ValueKey::from_value(&args[0])?;
                if let Some(v) = d.borrow().get(&key) {
                    return Ok(v.clone());
                }
                if args.len() == 2 {
                    return Ok(args[1].clone());
                }
                Err(RuntimeError::key_err("key not found"))
            }))
        }
        "set" => {
            let d = dict.clone();
            Ok(Value::builtin(field, move |vm, args| {
                if args.len() != 2 {
                    return Err(RuntimeError::type_err("set requires 2 arguments"));
                }
                vm.check_dict_write(&d, &args[0], &args[1])?;
                let key = ValueKey::from_value(&args[0])?;
                d.borrow_mut().insert(key, args[1].clone());
                Ok(Value::None)
            }))
        }
        "keys" => {
            let d = dict.clone();
            Ok(Value::builtin(field, move |_vm, _args| {
                let keys: Vec<Value> = d
                    .borrow()
                    .keys()
                    .map(crate::value::value_key_to_value)
                    .collect();
                Ok(Value::List(Shared::new(keys)))
            }))
        }
        "values" => {
            let d = dict.clone();
            Ok(Value::builtin(field, move |_vm, _args| {
                Ok(Value::List(Shared::new(
                    d.borrow().values().cloned().collect(),
                )))
            }))
        }
        "items" => {
            let d = dict.clone();
            Ok(Value::builtin(field, move |_vm, _args| {
                let pairs: Vec<Value> = d
                    .borrow()
                    .iter()
                    .map(|(k, v)| {
                        Value::List(Shared::new(vec![
                            crate::value::value_key_to_value(k),
                            v.clone(),
                        ]))
                    })
                    .collect();
                Ok(Value::List(Shared::new(pairs)))
            }))
        }
        "remove" => {
            let d = dict.clone();
            Ok(Value::builtin(field, move |_vm, args| {
                if args.len() != 1 {
                    return Err(RuntimeError::type_err("remove requires 1 argument"));
                }
                let key = ValueKey::from_value(&args[0])?;
                d.borrow_mut()
                    .remove(&key)
                    .ok_or_else(|| RuntimeError::key_err("key not found"))
            }))
        }
        "discard" => {
            let d = dict.clone();
            Ok(Value::builtin(field, move |_vm, args| {
                if args.len() != 1 {
                    return Err(RuntimeError::type_err("discard requires 1 argument"));
                }
                let key = ValueKey::from_value(&args[0])?;
                d.borrow_mut().remove(&key);
                Ok(Value::None)
            }))
        }
        "update" => {
            let d = dict.clone();
            Ok(Value::builtin(field, move |vm, args| {
                if args.is_empty() {
                    return Err(RuntimeError::type_err(
                        "update requires at least 1 argument",
                    ));
                }
                for arg in args {
                    let entries: Vec<(Value, Value)> = match arg {
                        Value::Dict(other) => other
                            .borrow()
                            .iter()
                            .map(|(k, v)| (crate::value::value_key_to_value(k), v.clone()))
                            .collect(),
                        other => {
                            let it = vm.to_iterator_shared(other)?;
                            let mut pairs = Vec::new();
                            while let Some(item) = vm.advance_iterator(&it)? {
                                let pair = match &item {
                                    Value::List(pair) => pair.borrow().clone(),
                                    Value::Tuple(t) => t.to_vec(),
                                    _ => {
                                        return Err(RuntimeError::type_err(
                                            "dict.update expects [key, value] pairs",
                                        ));
                                    }
                                };
                                if pair.len() != 2 {
                                    return Err(RuntimeError::type_err(
                                        "dict.update expects [key, value] pairs",
                                    ));
                                }
                                pairs.push((pair[0].clone(), pair[1].clone()));
                            }
                            pairs
                        }
                    };
                    let mut keys = Vec::with_capacity(entries.len());
                    for (k, v) in &entries {
                        vm.check_dict_write(&d, k, v)?;
                        keys.push(ValueKey::from_value(k)?);
                    }
                    let mut guard = d.borrow_mut();
                    for (key, (_, v)) in keys.into_iter().zip(entries) {
                        guard.insert(key, v);
                    }
                }
                Ok(Value::None)
            }))
        }
        "clear" => {
            let d = dict.clone();
            Ok(Value::builtin(field, move |_vm, _args| {
                d.borrow_mut().clear();
                Ok(Value::None)
            }))
        }
        "copy" => {
            let d = dict.clone();
            Ok(Value::builtin(field, move |_vm, _args| {
                Ok(Value::Dict(Shared::new(d.borrow().clone())))
            }))
        }
        _ => Err(RuntimeError::attr_err(format!(
            "dict has no method {field}"
        ))),
    }
}

#[allow(clippy::mutable_key_type)]
pub fn get_set_method(set: &Shared<crate::value::SetMap>, field: &str) -> Result<Value> {
    match field {
        "add" => {
            let s = set.clone();
            Ok(Value::builtin(field, move |vm, args| {
                if args.len() != 1 {
                    return Err(RuntimeError::type_err("add requires 1 argument"));
                }
                vm.check_set_element_write(&s, &args[0])?;
                s.borrow_mut().insert(ValueKey::from_value(&args[0])?);
                Ok(Value::None)
            }))
        }
        "remove" => {
            let s = set.clone();
            Ok(Value::builtin(field, move |_vm, args| {
                if args.len() != 1 {
                    return Err(RuntimeError::type_err("remove requires 1 argument"));
                }
                let key = ValueKey::from_value(&args[0])?;
                if !s.borrow_mut().remove(&key) {
                    return Err(RuntimeError::key_err("set.remove: element not found"));
                }
                Ok(Value::None)
            }))
        }
        "contains" => {
            let s = set.clone();
            Ok(Value::builtin(field, move |_vm, args| {
                if args.len() != 1 {
                    return Err(RuntimeError::type_err("contains requires 1 argument"));
                }
                let key = ValueKey::from_value(&args[0])?;
                Ok(Value::Bool(s.borrow().contains(&key)))
            }))
        }
        "discard" => {
            let s = set.clone();
            Ok(Value::builtin(field, move |_vm, args| {
                if args.len() != 1 {
                    return Err(RuntimeError::type_err("discard requires 1 argument"));
                }
                let key = ValueKey::from_value(&args[0])?;
                s.borrow_mut().remove(&key);
                Ok(Value::None)
            }))
        }
        "union" => {
            let s = set.clone();
            Ok(Value::builtin(field, move |vm, args| {
                if args.is_empty() {
                    return Err(RuntimeError::type_err(
                        "union requires at least 1 argument",
                    ));
                }
                let mut out = s.borrow().clone();
                for arg in args {
                    for key in collect_iterable_keys(vm, arg)? {
                        out.insert(key);
                    }
                }
                Ok(Value::Set(Shared::new(out)))
            }))
        }
        "intersection" => {
            let s = set.clone();
            Ok(Value::builtin(field, move |vm, args| {
                if args.is_empty() {
                    return Err(RuntimeError::type_err(
                        "intersection requires at least 1 argument",
                    ));
                }
                let mut out = s.borrow().clone();
                for arg in args {
                    let keys: FxHashSet<ValueKey> =
                        collect_iterable_keys(vm, arg)?.into_iter().collect();
                    let mut next = crate::value::SetMap::new();
                    for key in out.iter() {
                        if keys.contains(key) {
                            next.insert(key.clone());
                        }
                    }
                    out = next;
                }
                Ok(Value::Set(Shared::new(out)))
            }))
        }
        "difference" => {
            let s = set.clone();
            Ok(Value::builtin(field, move |vm, args| {
                if args.is_empty() {
                    return Err(RuntimeError::type_err(
                        "difference requires at least 1 argument",
                    ));
                }
                let mut out = s.borrow().clone();
                for arg in args {
                    for key in collect_iterable_keys(vm, arg)? {
                        out.remove(&key);
                    }
                }
                Ok(Value::Set(Shared::new(out)))
            }))
        }
        "symmetric_difference" => {
            let s = set.clone();
            Ok(Value::builtin(field, move |vm, args| {
                if args.is_empty() {
                    return Err(RuntimeError::type_err(
                        "symmetric_difference requires at least 1 argument",
                    ));
                }
                let mut out = s.borrow().clone();
                for arg in args {
                    let keys = collect_iterable_keys(vm, arg)?;
                    let rhs: FxHashSet<ValueKey> = keys.iter().cloned().collect();
                    let mut next = crate::value::SetMap::new();
                    for key in out.iter() {
                        if !rhs.contains(key) {
                            next.insert(key.clone());
                        }
                    }
                    for key in keys {
                        if !out.contains(&key) {
                            next.insert(key);
                        }
                    }
                    out = next;
                }
                Ok(Value::Set(Shared::new(out)))
            }))
        }
        "issubset" => {
            let s = set.clone();
            Ok(Value::builtin(field, move |vm, args| {
                if args.len() != 1 {
                    return Err(RuntimeError::type_err("issubset requires 1 argument"));
                }
                let keys: FxHashSet<ValueKey> =
                    collect_iterable_keys(vm, &args[0])?.into_iter().collect();
                let borrowed = s.borrow();
                Ok(Value::Bool(borrowed.iter().all(|k| keys.contains(k))))
            }))
        }
        "issuperset" => {
            let s = set.clone();
            Ok(Value::builtin(field, move |vm, args| {
                if args.len() != 1 {
                    return Err(RuntimeError::type_err("issuperset requires 1 argument"));
                }
                let keys = collect_iterable_keys(vm, &args[0])?;
                let borrowed = s.borrow();
                Ok(Value::Bool(keys.iter().all(|k| borrowed.contains(k))))
            }))
        }
        "update" => {
            let s = set.clone();
            Ok(Value::builtin(field, move |vm, args| {
                if args.is_empty() {
                    return Err(RuntimeError::type_err(
                        "update requires at least 1 argument",
                    ));
                }
                let mut pending = Vec::new();
                for arg in args {
                    let items = collect_iterable_values(vm, arg)?;
                    for item in &items {
                        vm.check_set_element_write(&s, item)?;
                        pending.push(ValueKey::from_value(item)?);
                    }
                }
                let mut guard = s.borrow_mut();
                for key in pending {
                    guard.insert(key);
                }
                Ok(Value::None)
            }))
        }
        "intersection_update" => {
            let s = set.clone();
            Ok(Value::builtin(field, move |vm, args| {
                if args.is_empty() {
                    return Err(RuntimeError::type_err(
                        "intersection_update requires at least 1 argument",
                    ));
                }
                let mut out = s.borrow().clone();
                for arg in args {
                    let keys: FxHashSet<ValueKey> =
                        collect_iterable_keys(vm, arg)?.into_iter().collect();
                    let mut next = crate::value::SetMap::new();
                    for key in out.iter() {
                        if keys.contains(key) {
                            next.insert(key.clone());
                        }
                    }
                    out = next;
                }
                *s.borrow_mut() = out;
                Ok(Value::None)
            }))
        }
        "difference_update" => {
            let s = set.clone();
            Ok(Value::builtin(field, move |vm, args| {
                if args.is_empty() {
                    return Err(RuntimeError::type_err(
                        "difference_update requires at least 1 argument",
                    ));
                }
                let mut out = s.borrow().clone();
                for arg in args {
                    for key in collect_iterable_keys(vm, arg)? {
                        out.remove(&key);
                    }
                }
                *s.borrow_mut() = out;
                Ok(Value::None)
            }))
        }
        "symmetric_difference_update" => {
            let s = set.clone();
            Ok(Value::builtin(field, move |vm, args| {
                if args.is_empty() {
                    return Err(RuntimeError::type_err(
                        "symmetric_difference_update requires at least 1 argument",
                    ));
                }
                let mut out = s.borrow().clone();
                for arg in args {
                    let keys = collect_iterable_keys(vm, arg)?;
                    let rhs: FxHashSet<ValueKey> = keys.iter().cloned().collect();
                    let mut next = crate::value::SetMap::new();
                    for key in out.iter() {
                        if !rhs.contains(key) {
                            next.insert(key.clone());
                        }
                    }
                    for key in keys {
                        if !out.contains(&key) {
                            next.insert(key);
                        }
                    }
                    out = next;
                }
                *s.borrow_mut() = out;
                Ok(Value::None)
            }))
        }
        "clear" => {
            let s = set.clone();
            Ok(Value::builtin(field, move |_vm, _args| {
                s.borrow_mut().clear();
                Ok(Value::None)
            }))
        }
        _ => Err(RuntimeError::attr_err(format!("set has no method {field}"))),
    }
}

/// 把任意可迭代对象展开为值列表（失败时保持原始错误）。
fn collect_iterable_values(vm: &mut Vm, value: &Value) -> Result<Vec<Value>> {
    let it = vm.to_iterator_shared(value)?;
    let mut out = Vec::new();
    while let Some(item) = vm.advance_iterator(&it)? {
        out.push(item);
    }
    Ok(out)
}

fn collect_iterable_keys(vm: &mut Vm, value: &Value) -> Result<Vec<ValueKey>> {
    collect_iterable_values(vm, value)?
        .iter()
        .map(ValueKey::from_value)
        .collect()
}

pub fn get_tuple_method(_tuple: &Arc<[Value]>, field: &str) -> Result<Value> {
    Err(RuntimeError::attr_err(format!(
        "tuple has no method {field}"
    )))
}

pub fn get_bytes_method(bytes: &Arc<Vec<u8>>, field: &str) -> Result<Value> {
    match field {
        "decode" => {
            let b = bytes.clone();
            Ok(Value::builtin(field, move |_vm, args| {
                if !args.is_empty() {
                    return Err(RuntimeError::type_err("decode takes no arguments"));
                }
                String::from_utf8(b.as_ref().clone())
                    .map(Value::Text)
                    .map_err(|_| RuntimeError::type_err("bytes are not valid UTF-8"))
            }))
        }
        "hex" => {
            let b = bytes.clone();
            Ok(Value::builtin(field, move |_vm, _args| {
                let mut out = String::with_capacity(b.len() * 2);
                for byte in b.iter() {
                    out.push_str(&format!("{byte:02x}"));
                }
                Ok(Value::Text(out))
            }))
        }
        _ => Err(RuntimeError::attr_err(format!(
            "bytes has no method {field}"
        ))),
    }
}
