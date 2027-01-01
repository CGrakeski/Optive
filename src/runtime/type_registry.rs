//! 预装核心类型：实例检查、类型形态、方法与构造器。
//!
//! 语言内建在启动时登记于此，按普通类型元数据处理 — 别处不再散落类型名字面量。

use std::sync::Arc;

use crate::error::RuntimeError;
use crate::shared::Shared;
use crate::value::{BuiltinFn, DictMap, Num, TypeSpecData, Value};
use crate::vm::Vm;

mod coercion;
mod containers;
mod forms;
mod magic;
mod primitive;

pub use coercion::{
    call_primitive_convert, call_primitive_ctor, type_convert_error, type_ctor_arity_error,
    type_ctor_error,
};
pub use forms::{
    is_type_form, type_form_accepts, type_form_implies, type_form_infer, type_form_match_distance,
};
pub use magic::{bind_primitive_method, try_call_primitive_magic};
pub use containers::{get_deque_method, get_heap_method};
pub use primitive::{
    CORE_GLOBAL_TYPE_NAMES, get_bytes_method, get_dict_method, get_list_method, get_set_method,
    get_text_method, get_tuple_method, global_type_names, is_builtin_base, is_registered_primitive,
    names, protocol_has_method, value_primitive_type,
};

use primitive::install_primitive_methods;

pub fn supports_convert(vm: &Vm, type_name: &str) -> bool {
    is_registered_primitive(type_name)
        || crate::c_types::lookup_c_type(type_name).is_some()
        || vm.struct_defs.contains_key(type_name)
        || vm.variant_defs.contains_key(type_name)
}

/// 该原始类型的构造器是否接受关键字参数（`deque(maxlen=)` / `heap(key=, reverse=)`）。
pub fn primitive_ctor_accepts_keywords(type_name: &str) -> bool {
    matches!(type_name, names::DEQUE | names::HEAP)
}

/// `name` 是否为已登记原始类型且 `val` 是其实例。
pub fn check_primitive_instance(vm: &Vm, val: &Value, type_name: &str) -> Option<bool> {
    Some(match type_name {
        n if n == names::NUM => matches!(val, Value::Num(_)),
        n if n == names::TEXT => matches!(val, Value::Text(_)) || struct_inherits_text(vm, val),
        n if n == names::BOOL => matches!(val, Value::Bool(_)),
        n if n == names::NONE => matches!(val, Value::None),
        n if n == names::LIST => matches!(val, Value::List(_)),
        n if n == names::DICT => matches!(val, Value::Dict(_)),
        n if n == names::SET => matches!(val, Value::Set(_)),
        n if n == names::DEQUE => matches!(val, Value::Deque(_)),
        n if n == names::HEAP => matches!(val, Value::Heap(_)),
        n if n == names::TUPLE => matches!(val, Value::Tuple(_)),
        n if n == names::BYTES => matches!(val, Value::Bytes(_)),
        n if n == names::ITERATOR => matches!(val, Value::Iterator(_)),
        n if n == names::TYPE => matches!(val, Value::TypeRef(_) | Value::TypeSpec(_)),
        "function" => matches!(
            val,
            Value::Function(_) | Value::Builtin(_) | Value::GenericFunction(_)
        ),
        n if n == names::PTR => matches!(val, Value::Ptr(_)),
        "Layout" => matches!(val, Value::Layout(_)),
        n if crate::sized::SizedNum::ALL_NAMES.contains(&n) => {
            matches!(val, Value::Sized(s) if s.type_name() == n)
        }
        n if crate::c_types::lookup_c_type(n).is_some() => crate::ffi::AbiType::from_type_name(n)
            .ok()
            .is_some_and(|abi| value_matches_abi(val, &abi)),
        _ => return None,
    })
}

fn value_matches_abi(val: &Value, abi: &crate::ffi::AbiType) -> bool {
    use crate::ffi::AbiType::{
        Bool, CStruct, CharPtr, F32, F64, I8, I16, I32, I64, Isize, Pointer, U8, U16, U32, U64,
        Usize, Void, WCharPtr,
    };
    match abi {
        Void => matches!(val, Value::None),
        Bool => matches!(val, Value::Bool(_)),
        I8 => matches!(val, Value::Sized(crate::sized::SizedNum::I8(_))),
        U8 => matches!(val, Value::Sized(crate::sized::SizedNum::U8(_))),
        I16 => matches!(val, Value::Sized(crate::sized::SizedNum::I16(_))),
        U16 => matches!(val, Value::Sized(crate::sized::SizedNum::U16(_))),
        I32 => matches!(val, Value::Sized(crate::sized::SizedNum::I32(_))),
        U32 => matches!(val, Value::Sized(crate::sized::SizedNum::U32(_))),
        I64 => matches!(val, Value::Sized(crate::sized::SizedNum::I64(_))),
        U64 => matches!(val, Value::Sized(crate::sized::SizedNum::U64(_))),
        Isize => matches!(val, Value::Sized(crate::sized::SizedNum::Isize(_))),
        Usize => matches!(val, Value::Sized(crate::sized::SizedNum::Usize(_))),
        F32 => matches!(val, Value::Sized(crate::sized::SizedNum::F32(_))),
        F64 => matches!(val, Value::Sized(crate::sized::SizedNum::F64(_))),
        Pointer | CharPtr | WCharPtr => {
            matches!(val, Value::Ptr(_) | Value::Text(_) | Value::None)
        }
        CStruct { name, .. } => matches!(val, Value::Struct(s) if s.def.name == *name),
    }
}

fn struct_inherits_text(vm: &Vm, val: &Value) -> bool {
    let Value::Struct(s) = val else {
        return false;
    };
    struct_name_is_a(vm, &s.def.name, names::TEXT)
}

pub fn struct_name_is_a(vm: &Vm, actual: &str, expected: &str) -> bool {
    if actual == expected {
        return true;
    }
    let Some(def) = vm.struct_defs.get(actual) else {
        return false;
    };
    let Some(base) = def.base.as_deref() else {
        return false;
    };
    if is_builtin_base(base) {
        base == expected
    } else {
        struct_name_is_a(vm, base, expected)
    }
}

pub fn struct_name_distance(vm: &Vm, actual: &str, expected: &str) -> Option<usize> {
    if actual == expected {
        return Some(0);
    }
    let def = vm.struct_defs.get(actual)?;
    let base = def.base.as_deref()?;
    if is_builtin_base(base) {
        if base == expected { Some(1) } else { None }
    } else {
        struct_name_distance(vm, base, expected).map(|d| d + 1)
    }
}

#[must_use]
pub fn sample_value_for_type_name(name: &str) -> Value {
    match name {
        names::NUM => Value::Num(Num::Small(0)),
        names::TEXT => Value::Text(String::new()),
        names::BOOL => Value::Bool(false),
        names::NONE => Value::None,
        names::LIST => Value::List(Shared::new(Vec::new())),
        names::DICT => Value::Dict(Shared::new(DictMap::new())),
        names::SET => Value::Set(Shared::new(crate::value::SetMap::new())),
        names::DEQUE => Value::Deque(Shared::new(crate::value::DequeInner::default())),
        names::HEAP => Value::Heap(Shared::new(crate::value::HeapInner::default())),
        names::TUPLE => Value::Tuple(Arc::from([])),
        names::BYTES => Value::Bytes(Arc::new(Vec::new())),
        names::ITERATOR => Value::Iterator(Shared::new(crate::value::IteratorState::from_list(
            Vec::new(),
        ))),
        other => Value::type_ref(other),
    }
}

/// 值的运行时类型（作类型表达式，供泛型推断）。
pub fn value_to_type_value(_vm: &Vm, val: &Value) -> Value {
    if let Some(ty) = primitive_value_to_type_value(val) {
        return ty;
    }
    match val {
        Value::Struct(s) => {
            if s.generic_args.is_empty() {
                Value::TypeRef(s.def.name.clone())
            } else {
                Value::TypeSpec(TypeSpecData::new(
                    s.def.name.clone(),
                    s.generic_args.clone(),
                ))
            }
        }
        Value::TypeSpec(_) | Value::TypeRef(_) => Value::TypeRef(names::TYPE.to_string()),
        _ => Value::TypeRef(val.type_name().to_string()),
    }
}

/// 将运行时类型操作数转为 类型值（供 `std.typing` 构造）。
#[must_use]
pub fn value_to_type_value_operand(val: &Value) -> Value {
    match val {
        Value::TypeRef(s) | Value::Text(s) => Value::TypeRef(s.clone()),
        Value::TypeSpec(spec) => {
            Value::TypeSpec(TypeSpecData::new(spec.name.clone(), spec.args.clone()))
        }
        other => Value::TypeRef(other.type_name().to_string()),
    }
}

/// `Literal(...)` 实参：把 num/bool/text 编码进 type value 名字，供运行时相等比较。
pub fn literal_operand_to_type_value(val: &Value) -> crate::Result<Value> {
    match val {
        Value::Text(s) => Ok(Value::TypeRef(format!("__lit_text:{s}"))),
        Value::Bool(b) => Ok(Value::TypeRef(format!("__lit_bool:{b}"))),
        Value::Num(n) => Ok(Value::TypeRef(format!("__lit_num:{n}"))),
        Value::None => Ok(Value::TypeRef("__lit_none".to_string())),
        other => Err(RuntimeError::msg(format!(
            "Literal does not support {}",
            other.type_name()
        ))),
    }
}

#[must_use]
pub fn primitive_value_to_type_value(val: &Value) -> Option<Value> {
    match val {
        Value::None => Some(Value::TypeRef(names::NONE.to_string())),
        Value::Bool(_) => Some(Value::TypeRef(names::BOOL.to_string())),
        Value::Num(_) => Some(Value::TypeRef(names::NUM.to_string())),
        Value::Text(_) => Some(Value::TypeRef(names::TEXT.to_string())),
        Value::List(lst) => {
            let elems: Vec<Value> = lst
                .borrow()
                .iter()
                .filter_map(|e| {
                    primitive_value_to_type_value(e)
                        .or_else(|| Some(Value::TypeRef(e.type_name().to_string())))
                })
                .collect();
            if elems.is_empty() {
                Some(Value::TypeSpec(TypeSpecData::new(
                    names::LIST,
                    vec![Value::TypeRef(names::NUM.to_string())],
                )))
            } else if elems
                .windows(2)
                .all(|w| crate::types::type_values_equal(&w[0], &w[1]))
            {
                Some(Value::TypeSpec(TypeSpecData::new(
                    names::LIST,
                    vec![elems[0].clone()],
                )))
            } else {
                Some(Value::TypeSpec(TypeSpecData::new(
                    names::LIST,
                    vec![Value::TypeSpec(TypeSpecData::new("Union", elems))],
                )))
            }
        }
        Value::Dict(_) => Some(Value::TypeRef(names::DICT.to_string())),
        Value::Set(_) => Some(Value::TypeRef(names::SET.to_string())),
        Value::Deque(_) => Some(Value::TypeRef(names::DEQUE.to_string())),
        Value::Heap(_) => Some(Value::TypeRef(names::HEAP.to_string())),
        Value::Tuple(t) => {
            if t.is_empty() {
                Some(Value::TypeRef(names::TUPLE.to_string()))
            } else {
                let params: Vec<Value> = t
                    .iter()
                    .map(|e| {
                        primitive_value_to_type_value(e)
                            .unwrap_or_else(|| Value::TypeRef(e.type_name().to_string()))
                    })
                    .collect();
                Some(Value::TypeSpec(TypeSpecData::new(names::TUPLE, params)))
            }
        }
        Value::Bytes(_) => Some(Value::TypeRef(names::BYTES.to_string())),
        Value::Iterator(_) => Some(Value::TypeRef(names::ITERATOR.to_string())),
        _ => None,
    }
}

fn install_primitive_type_globals(vm: &mut Vm) {
    for &ty in CORE_GLOBAL_TYPE_NAMES {
        vm.globals.or_insert_with(ty.into(), || Value::type_ref(ty));
    }
    // 优先使用元类型句柄，覆盖同名的旧式内建函数。
    vm.globals.insert("type".into(), Value::type_ref("type"));
    vm.globals
        .insert("Channel".into(), Value::type_ref("Channel"));
    vm.globals
        .insert("Stream".into(), Value::type_ref("Stream"));
    vm.globals.insert("Mutex".into(), Value::type_ref("Mutex"));
    vm.globals
        .insert("RWMutex".into(), Value::type_ref("RWMutex"));
    vm.globals
        .insert("RwLock".into(), Value::type_ref("RWMutex"));
    vm.globals
        .insert("WaitGroup".into(), Value::type_ref("WaitGroup"));
    vm.globals
        .insert("Semaphore".into(), Value::type_ref("Semaphore"));
    vm.globals.insert("Once".into(), Value::type_ref("Once"));
    vm.globals
        .insert("Barrier".into(), Value::type_ref("Barrier"));
    vm.globals.insert("Cond".into(), Value::type_ref("Cond"));
    vm.globals
        .insert("Atomic".into(), Value::type_ref("Atomic"));
}

fn primitive_convert_handler(type_name: &'static str) -> BuiltinFn {
    Arc::new(move |vm, args| {
        if args.len() != 2 {
            return Err(RuntimeError::type_err(
                "convert handler requires 2 arguments",
            ));
        }
        match call_primitive_convert(vm, type_name, &args[1]) {
            Some(result) => result,
            None => Err(type_convert_error(type_name, &args[1])),
        }
    })
}

fn dynamic_convert_handler(type_name: String) -> BuiltinFn {
    Arc::new(move |vm, args| {
        if args.len() != 2 {
            return Err(RuntimeError::type_err(
                "convert handler requires 2 arguments",
            ));
        }
        match call_primitive_convert(vm, &type_name, &args[1]) {
            Some(result) => result,
            None => Err(type_convert_error(&type_name, &args[1])),
        }
    })
}

fn install_primitive_convert_handlers(vm: &mut Vm) {
    let static_prims: &[&'static str] = &[
        "text", "num", "bool", "list", "iterator", "set", "tuple", "bytes", "ptr", "deque", "heap",
    ];
    let mut types: Vec<String> = static_prims
        .iter()
        .copied()
        .chain(crate::sized::SizedNum::ALL_NAMES.iter().copied())
        .map(str::to_string)
        .collect();
    types.extend(crate::c_types::all_c_type_convert_names());

    for ty in types {
        let table = vm.get_or_create_convert(&ty);
        let table_ref = table.borrow();
        let empty = table_ref.handlers.borrow().is_empty();
        drop(table_ref);
        if empty {
            let handler = if let Some(name) = static_prims
                .iter()
                .copied()
                .chain(crate::sized::SizedNum::ALL_NAMES.iter().copied())
                .find(|s| *s == ty.as_str())
            {
                primitive_convert_handler(name)
            } else {
                dynamic_convert_handler(ty.clone())
            };
            table.borrow().handlers.borrow_mut().push(Value::Builtin(
                crate::value::BuiltinObject::new("convert", handler),
            ));
        }
    }
}

/// 登记核心类型全局（`TypeRef`）与原始类型方法表。
pub fn install(vm: &mut Vm) {
    install_primitive_type_globals(vm);
    install_primitive_methods(vm);
    install_primitive_convert_handlers(vm);
}

/// 全部内建类型元数据的统一启动入口（原始类型、异常、traceback、AST）。
pub fn install_core_types(vm: &mut Vm) {
    install(vm);
    crate::exceptions::install(vm);
    crate::traceback::install(vm);
    crate::runtime_ast::register_ast_struct_types(vm);
}

#[cfg(test)]
mod primitive_name_sync {
    #[test]
    fn sized_names_match_all_primitives_tail() {
        use super::names::ALL_PRIMITIVES;
        use crate::sized::SizedNum;
        for name in SizedNum::ALL_NAMES {
            assert!(
                ALL_PRIMITIVES.contains(name),
                "{name} missing from ALL_PRIMITIVES"
            );
        }
        assert!(ALL_PRIMITIVES.contains(&"ptr"));
    }
}

#[cfg(test)]
mod primitive_method_sync {
    use super::*;

    #[test]
    fn protocol_methods_match_installed_primitive_methods() {
        let vm = Vm::new();
        for (type_name, methods) in &vm.primitive_methods {
            for method in methods.keys() {
                assert!(
                    protocol_has_method(type_name, method),
                    "protocol check is missing installed method {type_name}.{method}"
                );
            }
        }
        assert!(protocol_has_method(names::TEXT, "__radd__"));
        assert!(protocol_has_method(names::TEXT, "__mod__"));
        assert!(!protocol_has_method(names::TEXT, "__missing__"));
        assert!(!protocol_has_method("missing_type", "__len__"));
    }
}
