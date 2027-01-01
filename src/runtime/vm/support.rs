//! 索引/切片/属性/构造/泛型特化等运行时自由 helper。

use super::*;

pub(super) fn sanitize_coop_sleep_secs(secs: f64) -> f64 {
    const MAX_SECS: f64 = crate::concurrency::MAX_TIMEOUT_SECS;
    if secs.is_nan() || secs <= 0.0 {
        return 0.0;
    }
    if !secs.is_finite() {
        return MAX_SECS;
    }
    secs.min(MAX_SECS)
}

pub(super) fn unpack_genexpr_args_vm(item: Value, arity: usize) -> Result<Vec<Value>> {
    if arity <= 1 {
        return Ok(vec![item]);
    }
    match item {
        Value::List(l) => {
            let items = l.borrow().clone();
            if items.len() != arity {
                return Err(RuntimeError::msg(format!(
                    "generator expression expected {arity} values, got {}",
                    items.len()
                )));
            }
            Ok(items)
        }
        Value::Tuple(t) => {
            if t.len() != arity {
                return Err(RuntimeError::msg(format!(
                    "generator expression expected {arity} values, got {}",
                    t.len()
                )));
            }
            Ok(t.to_vec())
        }
        _ => Err(RuntimeError::type_err(
            "generator expression multi-binding requires list/tuple item",
        )),
    }
}

/// Failure leaves the fused span unexecuted so the original instructions can
/// perform BigInt promotion, object protocols, or precise exception reporting.
#[inline(always)]
pub(super) fn fused_integer_arithmetic(op: u8, a: i64, b: i64) -> Option<i64> {
    use crate::hot_code::{H_ADD_NUM, H_MOD_NUM, H_MUL_NUM, H_SUB_NUM};
    match op {
        H_ADD_NUM => a.checked_add(b),
        H_SUB_NUM => a.checked_sub(b),
        H_MUL_NUM => a.checked_mul(b),
        H_MOD_NUM if b != 0 => {
            let r = a.wrapping_rem(b);
            Some(if r != 0 && (r < 0) != (b < 0) {
                r + b
            } else {
                r
            })
        }
        _ => None,
    }
}

pub(super) fn compare_num(a: &Value, b: &Value) -> Result<i32> {
    match compare_values(a, b)? {
        std::cmp::Ordering::Less => Ok(-1),
        std::cmp::Ordering::Equal => Ok(0),
        std::cmp::Ordering::Greater => Ok(1),
    }
}

pub(super) fn index_value(vm: &mut Vm, obj: &Value, idx: &Value) -> Result<Value> {
    match (obj, idx) {
        #[cfg(feature = "python")]
        (Value::Python(object), index) => {
            crate::runtime::python::check_access(vm)?;
            object.invoke(optive_python_abi::INDEX, std::slice::from_ref(index))
        }
        (Value::TypeRef(type_name), idx)
            if types::is_generic_type_formable(vm, type_name)
                || crate::type_registry::is_type_form(type_name)
                || crate::ptr_registry::is_ptr_type_name(type_name) =>
        {
            let args = types::type_index_operand_to_args(idx)?;
            if let Some(def) = vm.struct_defs.get(type_name) {
                if !def.type_params.is_empty() && args.len() != def.type_params.len() {
                    return Err(RuntimeError::type_err(format!(
                        "struct {type_name} expects {} type argument(s), got {}",
                        def.type_params.len(),
                        args.len()
                    )));
                }
            } else if crate::ptr_registry::is_ptr_type_name(type_name) && args.len() != 1 {
                return Err(RuntimeError::type_err(
                    "ptr[T] expects exactly 1 type argument",
                ));
            }
            Ok(Value::TypeSpec(crate::value::TypeSpecData::new(
                type_name.clone(),
                args,
            )))
        }
        (Value::Ptr(addr), Value::Num(n)) => {
            let i = n
                .to_i64()
                .ok_or_else(|| RuntimeError::type_err("pointer index must be integer"))?;
            crate::ffi_extra::ptr_index_get(vm, *addr, i)
        }
        (Value::List(v), Value::Num(n)) => {
            let i = num_to_isize(n)?;
            let borrowed = v
                .try_borrow()
                .ok_or_else(|| RuntimeError::msg("list is already borrowed"))?;
            let len = borrowed.len() as isize;
            let idx = if i < 0 { len + i } else { i };
            if idx < 0 || idx >= len {
                return Err(RuntimeError::index_err("index out of range"));
            }
            Ok(borrowed[idx as usize].clone())
        }
        (Value::Tuple(t), Value::Num(n)) => {
            let i = num_to_isize(n)?;
            let len = t.len() as isize;
            let idx = if i < 0 { len + i } else { i };
            if idx < 0 || idx >= len {
                return Err(RuntimeError::index_err("index out of range"));
            }
            Ok(t[idx as usize].clone())
        }
        (Value::Frozen(frozen), Value::Num(n)) => match frozen.as_ref() {
            FrozenValue::List(items) => {
                let i = num_to_isize(n)?;
                let len = items.len() as isize;
                let index = if i < 0 { len + i } else { i };
                if index < 0 || index >= len {
                    return Err(RuntimeError::index_err("index out of range"));
                }
                Ok(items[index as usize].clone())
            }
            _ => Err(RuntimeError::unsupported("unsupported index operation")),
        },
        (Value::Bytes(b), Value::Num(n)) => {
            let i = num_to_isize(n)?;
            let len = b.len() as isize;
            let idx = if i < 0 { len + i } else { i };
            if idx < 0 || idx >= len {
                return Err(RuntimeError::index_err("index out of range"));
            }
            Ok(Value::Num(Num::Small(i64::from(b[idx as usize]))))
        }
        (Value::Text(s), Value::Num(n)) => {
            let i = num_to_isize(n)?;
            let chars: Vec<char> = s.chars().collect();
            let len = chars.len() as isize;
            let idx = if i < 0 { len + i } else { i };
            if idx < 0 || idx >= len {
                return Err(RuntimeError::index_err("index out of range"));
            }
            Ok(Value::Text(chars[idx as usize].to_string()))
        }
        (Value::Dict(d), key) => {
            let k = ValueKey::from_value(key)?;
            d.borrow()
                .get(&k)
                .cloned()
                .ok_or_else(|| RuntimeError::key_err("key not found"))
        }
        (Value::Deque(d), Value::Num(n)) => {
            let i = num_to_isize(n)?;
            let borrowed = d.borrow();
            let len = borrowed.items.len() as isize;
            let idx = if i < 0 { len + i } else { i };
            if idx < 0 || idx >= len {
                return Err(RuntimeError::index_err("deque index out of range"));
            }
            Ok(borrowed.items[idx as usize].clone())
        }
        (Value::Frozen(frozen), key) => match frozen.as_ref() {
            FrozenValue::Dict(items) => {
                let key = ValueKey::from_value(key)?;
                items
                    .iter()
                    .find(|(candidate, _)| candidate == &key)
                    .map(|(_, value)| value.clone())
                    .ok_or_else(|| RuntimeError::key_err("key not found"))
            }
            _ => Err(RuntimeError::unsupported("unsupported index operation")),
        },
        (Value::Struct(_), _) => vm.call_struct_method(obj, "__getitem__", vec![idx.clone()]),
        (Value::GenericFunction(template), idx) => {
            let type_args = type_args_from_runtime_index(idx)?;
            let func = specialize_generic_runtime(vm, template, type_args)?;
            Ok(Value::Function(func))
        }
        _ => Err(RuntimeError::unsupported("unsupported index operation")),
    }
}

pub(super) fn index_set(vm: &mut Vm, obj: &Value, idx: &Value, val: Value) -> Result<()> {
    match (obj, idx) {
        #[cfg(feature = "python")]
        (Value::Python(object), index) => {
            crate::runtime::python::check_access(vm)?;
            object
                .invoke(optive_python_abi::INDEX_SET, &[index.clone(), val])
                .map(|_| ())
        }
        (Value::Ptr(addr), Value::Num(n)) => {
            let i = n
                .to_i64()
                .ok_or_else(|| RuntimeError::type_err("pointer index must be integer"))?;
            crate::ffi_extra::ptr_index_set(vm, *addr, i, val)
        }
        (Value::List(v), Value::Num(n)) => {
            let i = num_to_isize(n)?;
            let len = v.borrow().len() as isize;
            let index = if i < 0 { len + i } else { i };
            if index < 0 || index >= len {
                return Err(RuntimeError::index_err("index out of range"));
            }
            vm.check_list_element_write(v, &val)?;
            v.borrow_mut()[index as usize] = val;
            Ok(())
        }
        (Value::Dict(d), key) => {
            vm.check_dict_write(d, key, &val)?;
            let k = ValueKey::from_value(key)?;
            d.borrow_mut().insert(k, val);
            Ok(())
        }
        (Value::Deque(d), Value::Num(n)) => {
            let i = num_to_isize(n)?;
            let mut inner = d.borrow_mut();
            let len = inner.items.len() as isize;
            let idx = if i < 0 { len + i } else { i };
            if idx < 0 || idx >= len {
                return Err(RuntimeError::index_err("deque index out of range"));
            }
            inner.items[idx as usize] = val;
            Ok(())
        }
        (Value::Struct(_), _) => {
            vm.call_struct_method(obj, "__setitem__", vec![idx.clone(), val])?;
            Ok(())
        }
        _ => Err(RuntimeError::unsupported("unsupported index assignment")),
    }
}

pub(super) fn slice_get(
    vm: &mut Vm,
    obj: &Value,
    start: &Value,
    end: &Value,
    step: &Value,
) -> Result<Value> {
    match obj {
        #[cfg(feature = "python")]
        Value::Python(object) => {
            crate::runtime::python::check_access(vm)?;
            object.invoke(
                optive_python_abi::SLICE_GET,
                &[start.clone(), end.clone(), step.clone()],
            )
        }
        Value::List(v) => {
            let len = v.borrow().len() as isize;
            let indices = compute_slice_indices(len, start, end, step)?;
            let out: Vec<Value> = indices.into_iter().map(|i| v.borrow()[i].clone()).collect();
            Ok(Value::List(Shared::new(out)))
        }
        Value::Tuple(t) => {
            let len = t.len() as isize;
            let indices = compute_slice_indices(len, start, end, step)?;
            let out: Vec<Value> = indices.into_iter().map(|i| t[i].clone()).collect();
            Ok(Value::Tuple(out.into()))
        }
        Value::Frozen(frozen) => match frozen.as_ref() {
            FrozenValue::List(items) => {
                let indices = compute_slice_indices(items.len() as isize, start, end, step)?;
                let out: Vec<Value> = indices.into_iter().map(|i| items[i].clone()).collect();
                Ok(Value::Frozen(Arc::new(FrozenValue::List(out.into()))))
            }
            _ => Err(RuntimeError::unsupported("unsupported slice operation")),
        },
        Value::Bytes(b) => {
            let len = b.len() as isize;
            let indices = compute_slice_indices(len, start, end, step)?;
            let out: Vec<u8> = indices.into_iter().map(|i| b[i]).collect();
            Ok(Value::Bytes(Arc::new(out)))
        }
        Value::Text(s) => {
            let chars: Vec<char> = s.chars().collect();
            let len = chars.len() as isize;
            let indices = compute_slice_indices(len, start, end, step)?;
            let out: String = indices.into_iter().map(|i| chars[i]).collect();
            Ok(Value::Text(out))
        }
        Value::Deque(_) => Err(RuntimeError::type_err(
            "deque does not support slicing; convert with list.(d) first",
        )),
        Value::Struct(_) => vm.call_struct_method(
            obj,
            "__getitem__",
            vec![start.clone(), end.clone(), step.clone()],
        ),
        _ => Err(RuntimeError::unsupported("unsupported slice operation")),
    }
}

pub(super) fn slice_set(
    vm: &mut Vm,
    obj: &Value,
    start: &Value,
    end: &Value,
    step: &Value,
    val: Value,
) -> Result<()> {
    #[cfg(feature = "python")]
    if let Value::Python(object) = obj {
        crate::runtime::python::check_access(vm)?;
        return object
            .invoke(
                optive_python_abi::SLICE_SET,
                &[start.clone(), end.clone(), step.clone(), val],
            )
            .map(|_| ());
    }
    match obj {
        Value::List(v) => {
            let len = v.borrow().len() as isize;
            let indices = compute_slice_indices(len, start, end, step)?;
            let replacements = match &val {
                Value::List(rhs) => rhs.borrow().clone(),
                other => vec![other.clone()],
            };
            if replacements.len() != indices.len() {
                return Err(RuntimeError::value_err("slice assignment length mismatch"));
            }
            let mut list = v.borrow_mut();
            for (i, item) in indices.into_iter().zip(replacements) {
                list[i] = item;
            }
            Ok(())
        }
        Value::Text(_) => Err(RuntimeError::value_err(
            "text does not support slice assignment",
        )),
        Value::Struct(_) => {
            vm.call_struct_method(
                obj,
                "__setitem__",
                vec![start.clone(), end.clone(), step.clone(), val],
            )?;
            Ok(())
        }
        _ => Err(RuntimeError::unsupported("unsupported slice assignment")),
    }
}

pub(super) fn del_index(vm: &mut Vm, obj: &Value, idx: &Value) -> Result<()> {
    match (obj, idx) {
        #[cfg(feature = "python")]
        (Value::Python(object), index) => {
            crate::runtime::python::check_access(vm)?;
            object
                .invoke(optive_python_abi::DELETE, std::slice::from_ref(index))
                .map(|_| ())
        }
        (Value::List(v), Value::Num(n)) => {
            let i = num_to_isize(n)?;
            let len = v.borrow().len() as isize;
            let index = if i < 0 { len + i } else { i };
            if index < 0 || index >= len {
                return Err(RuntimeError::index_err("index out of range"));
            }
            v.borrow_mut().remove(index as usize);
            Ok(())
        }
        (Value::Dict(d), key) => {
            let k = ValueKey::from_value(key)?;
            if d.borrow_mut().remove(&k).is_none() {
                return Err(RuntimeError::key_err("key not found"));
            }
            Ok(())
        }
        (Value::Deque(d), Value::Num(n)) => {
            let i = num_to_isize(n)?;
            let mut inner = d.borrow_mut();
            let len = inner.items.len() as isize;
            let idx = if i < 0 { len + i } else { i };
            if idx < 0 || idx >= len {
                return Err(RuntimeError::index_err("deque index out of range"));
            }
            inner.items.remove(idx as usize);
            Ok(())
        }
        (Value::Struct(_), _) => {
            vm.call_struct_method(obj, "__delitem__", vec![idx.clone()])?;
            Ok(())
        }
        _ => Err(RuntimeError::unsupported("unsupported del index operation")),
    }
}

pub(super) fn del_attr(vm: &mut Vm, obj: &Value, field: &str) -> Result<()> {
    #[cfg(feature = "python")]
    if let Value::Python(object) = obj {
        crate::runtime::python::check_access(vm)?;
        return object
            .invoke(optive_python_abi::DEL_ATTR, &[Value::Text(field.into())])
            .map(|_| ());
    }
    if let Value::Struct(s) = obj {
        if s.def.fields.iter().any(|f| f == field) {
            return Err(RuntimeError::msg(format!(
                "cannot delete declared field {field}"
            )));
        }
        vm.call_struct_method(obj, "__delattr__", vec![Value::Text(field.to_string())])?;
        Ok(())
    } else {
        Err(RuntimeError::attr_err("del attribute on non-struct"))
    }
}

pub(super) const fn is_slice_omitted(v: &Value) -> bool {
    matches!(v, Value::None)
}

pub(super) fn slice_bound_to_isize(bound: &Value, len: isize, is_end: bool) -> Result<isize> {
    if is_slice_omitted(bound) {
        return Ok(if is_end { len } else { 0 });
    }
    let i = match bound {
        Value::Num(n) => num_to_isize(n)?,
        _ => return Err(RuntimeError::type_err("slice bound must be num")),
    };
    Ok(if i < 0 { len + i } else { i })
}

pub(super) fn compute_slice_indices(
    len: isize,
    start: &Value,
    end: &Value,
    step: &Value,
) -> Result<Vec<usize>> {
    let step_val = if is_slice_omitted(step) {
        1
    } else {
        match step {
            Value::Num(n) => num_to_isize(n)?,
            _ => return Err(RuntimeError::type_err("slice step must be num")),
        }
    };
    if step_val == 0 {
        return Err(RuntimeError::value_err("slice step cannot be zero"));
    }

    let mut start_val = slice_bound_to_isize(start, len, false)?;
    let mut end_val = slice_bound_to_isize(end, len, true)?;

    if step_val > 0 {
        start_val = start_val.clamp(0, len);
        end_val = end_val.clamp(0, len);
        if start_val >= end_val {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut i = start_val;
        while i < end_val {
            out.push(i as usize);
            i += step_val;
        }
        Ok(out)
    } else {
        if is_slice_omitted(start) {
            start_val = len - 1;
        }
        if is_slice_omitted(end) {
            end_val = -1;
        }
        start_val = start_val.clamp(-1, len - 1);
        end_val = end_val.clamp(-1, len - 1);
        if start_val <= end_val {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut i = start_val;
        while i > end_val {
            out.push(i as usize);
            i += step_val;
        }
        Ok(out)
    }
}

pub(super) fn try_variant_case_convert(
    vm: &Vm,
    case_struct_name: &str,
    value: &Value,
) -> Option<Result<Value>> {
    let parent_variant = vm
        .variant_defs
        .values()
        .into_iter()
        .find(|vdef| vdef.cases.iter().any(|c| c.struct_name == case_struct_name))?;
    let Value::Variant(v) = value else {
        return Some(Err(type_registry::type_convert_error(
            case_struct_name,
            value,
        )));
    };
    if v.def.name != parent_variant.name && v.inst_name != parent_variant.name {
        return Some(Err(RuntimeError::type_err(format!(
            "cannot convert variant {} to {case_struct_name}",
            v.inst_name
        ))));
    }
    let Value::Struct(s) = &v.payload else {
        return Some(Err(RuntimeError::type_err(format!(
            "variant payload is not a case struct for {case_struct_name}"
        ))));
    };
    if s.def.name != case_struct_name {
        return Some(Err(RuntimeError::type_err(format!(
            "variant case {} does not match {case_struct_name}",
            s.def.name
        ))));
    }
    if s.def.fields.len() == 1 {
        return Some(Ok(s.slots.borrow()[0].clone()));
    }
    Some(Ok(value.clone()))
}

pub(super) fn wrap_variant_payload(
    vm: &mut Vm,
    inst_name: &str,
    generic_args: Option<Vec<Value>>,
    payload: Value,
) -> Result<Value> {
    let vdef = vm
        .variant_defs
        .get(inst_name)
        .ok_or_else(|| RuntimeError::msg(format!("unknown variant: {inst_name}")))?;
    let case_idx = match &payload {
        Value::Struct(s) => vdef
            .cases
            .iter()
            .position(|c| c.struct_name == s.def.name)
            .ok_or_else(|| {
                RuntimeError::msg(format!(
                    "payload is not a case of variant {inst_name}: {}",
                    s.def.name
                ))
            })?,
        _ => {
            return Err(RuntimeError::type_err(format!(
                "variant {inst_name} expects case struct payload, got {}",
                payload.type_name()
            )));
        }
    };
    Ok(crate::enum_variant::wrap_variant(
        inst_name,
        &vdef,
        generic_args.unwrap_or_default(),
        case_idx,
        payload,
    ))
}

pub(super) fn variant_type_attr(vm: &mut Vm, variant_name: &str, field: &str) -> Result<Value> {
    let vdef = vm
        .variant_defs
        .get(variant_name)
        .ok_or_else(|| RuntimeError::msg(format!("unknown variant: {variant_name}")))?;
    if let Some(case) = vdef.cases.iter().find(|c| c.name == field) {
        let struct_name = case.struct_name.clone();
        return Ok(Value::builtin(field, move |vm, args| {
            make_struct(vm, &struct_name, args.to_vec(), None, DictMap::new())
        }));
    }
    Err(RuntimeError::attr_err(format!(
        "variant {variant_name} has no case {field}"
    )))
}

pub(super) fn enum_type_attr(vm: &mut Vm, enum_name: &str, field: &str) -> Result<Value> {
    let def = vm
        .enum_defs
        .get(enum_name)
        .ok_or_else(|| RuntimeError::msg(format!("unknown enum: {enum_name}")))?;
    if let Some(func) = def.methods.get(field) {
        let cls = Value::type_ref(enum_name);
        let func = func.clone();
        return Ok(Value::builtin(field, move |vm, args| {
            let mut full_args = vec![cls.clone()];
            full_args.extend_from_slice(args);
            vm.call_user_function(func.clone(), full_args)
        }));
    }
    if field == "name_of" {
        let enum_name = enum_name.to_string();
        return Ok(Value::builtin("name_of", move |vm, args| {
            crate::enum_variant::enum_name_of(vm, &enum_name, args)
        }));
    }
    if let Some(idx) = def.members.iter().position(|m| m.name == field) {
        return Ok(crate::enum_variant::enum_member_value(&def, idx));
    }
    Err(RuntimeError::attr_err(format!(
        "enum {enum_name} has no member or method {field}"
    )))
}

pub(super) fn type_spec_attr(
    vm: &mut Vm,
    name: &str,
    type_args: &[Value],
    field: &str,
) -> Result<Value> {
    if let Some(vdef) = vm.variant_defs.get(name)
        && vdef.cases.iter().any(|c| c.name == field)
    {
        let struct_name = crate::enum_variant::case_struct_name(name, field);
        let generic_args = type_args.to_vec();
        return Ok(Value::builtin(field, move |vm, args| {
            make_struct(
                vm,
                &struct_name,
                args.to_vec(),
                Some(generic_args.clone()),
                DictMap::new(),
            )
        }));
    }
    if vm.struct_defs.contains_key(name) {
        return Err(RuntimeError::attr_err(format!(
            "type spec has no attribute {field}"
        )));
    }
    Err(RuntimeError::msg(format!("unknown type spec {name}")))
}

pub(super) fn resolve_type_ref_attr(vm: &mut Vm, type_name: &str, field: &str) -> Result<Value> {
    if vm.enum_defs.contains_key(type_name) {
        return enum_type_attr(vm, type_name, field);
    }
    if vm.variant_defs.contains_key(type_name) {
        return variant_type_attr(vm, type_name, field);
    }
    if field == "__convert__" && type_registry::supports_convert(vm, type_name) {
        let table = vm.get_or_create_convert(type_name);
        return Ok(Value::Dispatch(table));
    }
    Err(RuntimeError::attr_err(format!(
        "type {type_name} has no attribute {field}"
    )))
}

pub(super) fn get_attr(vm: &mut Vm, obj: &Value, field: &str) -> Result<Value> {
    if let Some(v) = type_registry::bind_primitive_method(vm, obj, field) {
        return Ok(v);
    }
    match obj {
        #[cfg(feature = "python")]
        Value::Python(object) => {
            crate::runtime::python::check_access(vm)?;
            if field == "__exit__" {
                let object = object.clone();
                return Ok(Value::builtin("Python.__exit__", move |vm, args| {
                    object.context_exit(vm, args)
                }));
            }
            object.get(field)
        }
        Value::Module(m) => {
            let module = m.borrow();
            module
                .get_attr(field)
                .ok_or_else(|| RuntimeError::attr_err(format!("module has no export '{field}'")))
        }
        Value::Dispatch(table) if field == "__dispatch__" => {
            Ok(Value::List(table.borrow().handlers.clone()))
        }
        Value::TypeRef(type_name) => resolve_type_ref_attr(vm, type_name, field),
        Value::Text(s) => type_registry::get_text_method(s, field),
        Value::TypeSpec(spec) => type_spec_attr(vm, &spec.name, &spec.args, field),
        Value::EnumMember(m) if field == "__value__" => Ok(Value::Num(
            crate::enum_variant::enum_member_numeric_value(m),
        )),
        Value::EnumMember(_) => Err(RuntimeError::attr_err(format!(
            "enum member has no field {field}"
        ))),
        Value::Variant(v) if field == "value" || field == "__payload__" => Ok(v.payload.clone()),
        Value::List(list) => type_registry::get_list_method(list, field),
        Value::Dict(dict) => type_registry::get_dict_method(dict, field),
        Value::Set(set) => type_registry::get_set_method(set, field),
        Value::Deque(deque) => type_registry::get_deque_method(deque, field),
        Value::Heap(heap) => type_registry::get_heap_method(heap, field),
        Value::Tuple(tuple) => type_registry::get_tuple_method(tuple, field),
        Value::Bytes(bytes) => type_registry::get_bytes_method(bytes, field),
        Value::Task(t) => crate::concurrency::get_task_method(t, field),
        Value::Channel(ch) => crate::concurrency::get_channel_method(ch, field),
        Value::Stream(s) => crate::concurrency::get_stream_method(s, field),
        Value::Mutex(m) => crate::concurrency::get_mutex_method(m, field),
        Value::MutexGuard(m) => crate::concurrency::get_mutex_guard_method(m, field),
        Value::Sync(s) => crate::concurrency::get_sync_method(s, field),
        Value::SyncGuard(g) => crate::concurrency::get_sync_guard_method(g, field),
        Value::RuntimeAst(node) if field == "bind" => {
            // `quote{...}.bind(a = e1, b = e2)`：占位符替换（§3.4）。
            let node_a = node.clone();
            let node_b = node.clone();
            Ok(Value::builtin_with_keywords(
                "ast.bind",
                move |_vm, args| {
                    if args.is_empty() {
                        return Ok((*node_a).clone().into_value());
                    }
                    if args.len() != 1 {
                        return Err(RuntimeError::msg(".bind 需要 key=value 命名实参"));
                    }
                    let binds = vec![(String::new(), args[0].clone())];
                    let out = crate::runtime_ast::bind_quote_node(&node_a, &binds)?;
                    Ok(out.into_value())
                },
                move |_vm, _args, kwargs| {
                    let binds: Vec<(String, Value)> = kwargs
                        .iter()
                        .map(|(k, v)| (value_key_to_display(k), v.clone()))
                        .collect();
                    let out = if binds.is_empty() {
                        (*node_b).clone()
                    } else {
                        crate::runtime_ast::bind_quote_node(&node_b, &binds)?
                    };
                    Ok(out.into_value())
                },
            ))
        }
        Value::Struct(s) => {
            if let Some(idx) = s.def.fields.iter().position(|f| f == field) {
                return Ok(s.slots.borrow()[idx].clone());
            }
            if let Some(func) = s.def.methods.get(field) {
                let self_val = obj.clone();
                let func = func.clone();
                let kw_self = self_val.clone();
                let kw_func = func.clone();
                let roots = vec![obj.clone(), Value::Function(func.clone())];
                return Ok(Value::builtin_with_keywords(
                    field,
                    move |vm, args| {
                        let mut full_args = vec![self_val.clone()];
                        full_args.extend_from_slice(args);
                        vm.call_user_function(func.clone(), full_args)
                    },
                    move |vm, args, kwargs| {
                        let mut full_args = vec![kw_self.clone()];
                        full_args.extend_from_slice(args);
                        vm.call_user_function_with_keywords(
                            kw_func.clone(),
                            full_args,
                            kwargs.clone(),
                        )
                    },
                )
                .with_builtin_roots(roots));
            }
            if let Some(overloads) = s.def.overloads.get(field) {
                let self_val = obj.clone();
                let overloads = overloads.clone();
                let kw_self = self_val.clone();
                let kw_overloads = overloads.clone();
                let mut roots = vec![obj.clone()];
                roots.extend(overloads.iter().cloned().map(Value::Function));
                return Ok(Value::builtin_with_keywords(
                    field,
                    move |vm, args| {
                        let mut full_args = vec![self_val.clone()];
                        full_args.extend_from_slice(args);
                        vm.dispatch_overload(&overloads, &full_args)
                    },
                    move |vm, args, kwargs| {
                        let mut full_args = vec![kw_self.clone()];
                        full_args.extend_from_slice(args);
                        vm.dispatch_overload_with_keywords(
                            &kw_overloads,
                            &full_args,
                            kwargs.clone(),
                        )
                    },
                )
                .with_builtin_roots(roots));
            }
            Err(RuntimeError::attr_err(format!("no field {field}")))
        }
        _ => {
            if let Some(f) = vm.functions.get(field) {
                return Ok(Value::Function(f));
            }
            Err(RuntimeError::attr_err(format!("no attribute {field}")))
        }
    }
}

pub(super) fn set_field(vm: &mut Vm, obj: &Value, field: &str, val: Value) -> Result<()> {
    #[cfg(feature = "python")]
    if let Value::Python(object) = obj {
        crate::runtime::python::check_access(vm)?;
        return object
            .invoke(optive_python_abi::SET, &[Value::Text(field.into()), val])
            .map(|_| ());
    }
    if let Value::Struct(s) = obj {
        let idx = s
            .def
            .fields
            .iter()
            .position(|f| f == field)
            .ok_or_else(|| RuntimeError::attr_err(format!("no field {field}")))?;
        let constructing = vm
            .struct_constructions
            .iter()
            .rposition(|(instance, _)| Arc::ptr_eq(instance, s));
        let first_initialization =
            constructing.is_some_and(|state| !vm.struct_constructions[state].1[idx]);
        if !s.def.mutable_fields[idx] && !first_initialization {
            return Err(RuntimeError::attr_err(format!(
                "field {field} is not mutable"
            )));
        }
        if let Some(info) = s.def.field_types.get(idx)
            && info.strict
            && let Some(ref ty_expr) = info.type_expr
        {
            let subs: std::collections::HashMap<String, Value> = s
                .def
                .type_params
                .iter()
                .zip(s.generic_args.iter())
                .map(|((p, _), v)| (p.clone(), v.clone()))
                .collect();
            let subbed = types::substitute_type_annotation(ty_expr, &subs);
            let resolved = types::eval_type_annotation(vm, &subbed)?;
            if let Some(detail) = types::type_check_error(vm, &val, &resolved) {
                let msg = format!("field '{field}': {detail}");
                let exc = exceptions::make_exception(vm, "TypeError", msg)?;
                vm.throw_value(exc)?;
                return Ok(());
            }
            types::seal_container_contract(vm, &val, &resolved);
        }
        s.slots.borrow_mut()[idx] = val;
        if let Some(state) = constructing {
            vm.struct_constructions[state].1[idx] = true;
        }
        Ok(())
    } else if matches!(obj, Value::Deque(_) | Value::Heap(_)) {
        Err(RuntimeError::attr_err(format!(
            "{} has no writable field {field}",
            obj.type_name()
        )))
    } else {
        Err(RuntimeError::msg("set_field on non-struct"))
    }
}

pub(super) fn make_struct(
    vm: &mut Vm,
    name: &str,
    args: Vec<Value>,
    explicit_generics: Option<Vec<Value>>,
    mut kwargs: DictMap,
) -> Result<Value> {
    let def = vm
        .struct_defs
        .get(name)
        .ok_or_else(|| RuntimeError::msg(format!("unknown struct: {name}")))?;
    let has_init = def.methods.contains_key("__init__") || def.overloads.contains_key("__init__");
    let allow_partial = !has_init
        && def.fields.len() == 2
        && def.fields.get(1).map(String::as_str) == Some("traceback")
        && args.len() == 1;
    let mut slots = vec![Value::None; def.fields.len()];
    let mut initialized = vec![false; def.fields.len()];
    if !has_init {
        if args.len() > def.fields.len() {
            return Err(RuntimeError::type_err(format!(
                "struct {name} expects at most {} args, got {}",
                def.fields.len(),
                args.len()
            )));
        }
        for (index, value) in args.iter().enumerate() {
            slots[index] = value.clone();
            initialized[index] = true;
        }
        for index in 0..def.fields.len() {
            if let Some(value) = kwargs.remove(&ValueKey::Text(def.fields[index].clone())) {
                if initialized[index] {
                    return Err(RuntimeError::type_err(format!(
                        "struct {name} got multiple values for field '{}'",
                        def.fields[index]
                    )));
                }
                slots[index] = value;
                initialized[index] = true;
            }
        }
        if !kwargs.is_empty() {
            return Err(RuntimeError::type_err(format!(
                "struct {name} got unknown field argument(s): {}",
                kwargs
                    .keys()
                    .map(value_key_to_display)
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        if allow_partial {
            initialized[1] = true;
        }
        for (index, field) in def.fields.iter().enumerate() {
            if !initialized[index]
                && def
                    .field_defaults
                    .get(index)
                    .and_then(Option::as_ref)
                    .is_none()
            {
                return Err(RuntimeError::type_err(format!(
                    "struct {name} missing required field '{field}'"
                )));
            }
        }
    }

    let generic_args = if let Some(explicit) = explicit_generics {
        if explicit.len() != def.type_params.len() {
            return Err(RuntimeError::type_err(format!(
                "struct {name} expects {} type argument(s), got {}",
                def.type_params.len(),
                explicit.len()
            )));
        }
        explicit
    } else if !def.type_params.is_empty() {
        let mut inferred = HashMap::new();
        if has_init {
            if let Some(func) = def.methods.get("__init__") {
                for (index, param) in func.params.iter().skip(1).enumerate() {
                    let value = args
                        .get(index)
                        .or_else(|| kwargs.get(&ValueKey::Text(param.name.clone())));
                    if let (Some(value), Some(annotation)) = (value, &param.type_expr)
                        && let Some(ty) = types::static_type_value_from_expr(annotation)
                    {
                        let actual = types::value_to_type_value(vm, value);
                        types::infer_from_field_type_inner(&ty, &actual, &mut inferred);
                    }
                }
            }
        } else {
            for (index, value) in slots.iter().enumerate() {
                if !initialized[index] {
                    continue;
                }
                if let Some(annotation) = def
                    .field_types
                    .get(index)
                    .and_then(|info| info.type_expr.as_ref())
                    && let Some(ty) = types::static_type_value_from_expr(annotation)
                {
                    let actual = types::value_to_type_value(vm, value);
                    types::infer_from_field_type_inner(&ty, &actual, &mut inferred);
                }
            }
        }
        def.type_params
            .iter()
            .map(|(param, _)| {
                inferred.get(param).cloned().ok_or_else(|| {
                    RuntimeError::type_err(format!(
                        "cannot infer type parameter '{param}' for struct {name}"
                    ))
                })
            })
            .collect::<Result<Vec<_>>>()?
    } else {
        Vec::new()
    };

    if !types::check_type_param_bounds(vm, &def.type_params, &generic_args) {
        return Err(RuntimeError::type_err(format!(
            "type argument out of bounds for {name}"
        )));
    }
    let subs: HashMap<String, Value> = def
        .type_params
        .iter()
        .zip(&generic_args)
        .map(|((param, _), value)| (param.clone(), value.clone()))
        .collect();
    let instance = Arc::new(crate::value::StructInstance {
        def: def.clone(),
        slots: SyncCell::new(slots),
        generic_args,
    });
    let value = Value::Struct(instance.clone());
    vm.track_value(&value);
    // This roots the instance during default expressions and grants an
    // immutable field exactly one initialization write within construction.
    vm.struct_constructions
        .push((instance.clone(), initialized));
    let result = (|| {
        for (index, initializer) in def.field_defaults.iter().enumerate() {
            if vm
                .struct_constructions
                .last()
                .is_some_and(|state| state.1[index])
            {
                continue;
            }
            if let Some(initializer) = initializer {
                let default = vm.call_user_function(initializer.clone(), vec![value.clone()])?;
                if vm.active_exception.is_some() {
                    return Ok(Value::None);
                }
                set_field(vm, &value, &def.fields[index], default)?;
                if vm.active_exception.is_some() {
                    return Ok(Value::None);
                }
            }
        }
        if has_init {
            let mut full_args = vec![value.clone()];
            full_args.extend(args);
            if let Some(func) = def.methods.get("__init__") {
                let func = constructor_function_types(func, &subs);
                vm.call_user_function_with_keywords(func, full_args, kwargs)?;
            } else if let Some(overloads) = def.overloads.get("__init__") {
                let overloads: Vec<_> = overloads
                    .iter()
                    .map(|func| constructor_function_types(func, &subs))
                    .collect();
                vm.dispatch_overload_with_keywords(&overloads, &full_args, kwargs)?;
            }
            if vm.active_exception.is_some() {
                return Ok(Value::None);
            }
        }
        if let Some((_, initialized)) = vm.struct_constructions.last()
            && let Some(index) = initialized.iter().position(|ready| !ready)
        {
            return Err(RuntimeError::type_err(format!(
                "struct {name} constructor did not initialize field '{}'",
                def.fields[index]
            )));
        }
        // Strong contracts apply to the finished instance, not its temporary
        // empty slots before __init__ has assigned them.
        let finished_slots = instance.slots.borrow().clone();
        for (index, item) in finished_slots.iter().enumerate() {
            if let Some(info) = def.field_types.get(index).filter(|info| info.strict)
                && let Some(annotation) = &info.type_expr
            {
                let annotation = types::substitute_type_annotation(annotation, &subs);
                let ty = types::eval_type_annotation(vm, &annotation)?;
                if let Some(detail) = types::type_check_error(vm, item, &ty) {
                    return Err(RuntimeError::type_err(format!(
                        "field '{}': {detail}",
                        def.fields[index]
                    )));
                }
                types::seal_container_contract(vm, item, &ty);
            }
        }
        Ok(value)
    })();
    // Also revoke initialization writes when a default or __init__ throws.
    vm.struct_constructions.pop();
    result
}

pub(super) fn constructor_function_types(
    func: &Arc<FunctionObject>,
    subs: &HashMap<String, Value>,
) -> Arc<FunctionObject> {
    if subs.is_empty() {
        return func.clone();
    }
    let mut function = (**func).clone();
    for param in &mut function.params {
        if let Some(annotation) = &param.type_expr {
            param.type_expr = Some(types::substitute_type_annotation(annotation, subs));
        }
    }
    if let Some(annotation) = &function.return_type {
        function.return_type = Some(types::substitute_type_annotation(annotation, subs));
    }
    function.param_types.clear();
    function.return_type_value = None;
    function.set_types_resolved(false);
    Arc::new(function)
}

pub(super) fn seq_items_for_unpack(v: &Value) -> Result<Vec<Value>> {
    match v {
        Value::List(lst) => Ok(lst.borrow().clone()),
        Value::Tuple(t) => Ok(t.to_vec()),
        _ => Err(RuntimeError::type_err("can only unpack list or tuple")),
    }
}

pub(super) fn num_to_isize(n: &Num) -> Result<isize> {
    match n {
        Num::Small(i) => Ok(*i as isize),
        Num::Int(i) => i
            .as_ref()
            .try_into()
            .map_err(|_| RuntimeError::index_err("index too large")),
        Num::Rat(r) => {
            if r.denom() == &num_traits::One::one() {
                let i: i64 = r
                    .numer()
                    .try_into()
                    .map_err(|_| RuntimeError::type_err("bad index"))?;
                Ok(i as isize)
            } else {
                Err(RuntimeError::type_err("index must be integer"))
            }
        }
    }
}

/// select 非阻塞试收：沿拉取包装找到底层 Channel；纯列表流视为立即就绪。
pub(super) fn select_try_recv_from_iter(
    it: &Shared<IteratorState>,
) -> Result<Option<Option<Value>>> {
    use crate::value::IteratorKind;
    match &mut it.borrow_mut().kind {
        IteratorKind::Channel { channel } => Ok(channel.borrow_mut().try_recv()),
        IteratorKind::Take { remaining, source } => {
            if *remaining == 0 {
                return Ok(Some(None));
            }
            let source = source.clone();
            match select_try_recv_from_iter(&source)? {
                Some(Some(v)) => {
                    *remaining -= 1;
                    Ok(Some(Some(v)))
                }
                other => Ok(other),
            }
        }
        IteratorKind::Skip { remaining, source } => {
            let source = source.clone();
            while *remaining > 0 {
                match select_try_recv_from_iter(&source)? {
                    Some(Some(_)) => *remaining -= 1,
                    Some(None) => return Ok(Some(None)),
                    None => return Ok(None),
                }
            }
            select_try_recv_from_iter(&source)
        }
        IteratorKind::List { items, index } => {
            if *index >= items.len() {
                Ok(Some(None))
            } else {
                let v = items[*index].clone();
                *index += 1;
                Ok(Some(Some(v)))
            }
        }
        IteratorKind::Map { .. }
        | IteratorKind::Filter { .. }
        | IteratorKind::GenExpr { .. }
        | IteratorKind::Enumerate { .. }
        | IteratorKind::Chain { .. }
        | IteratorKind::User { .. } => Err(RuntimeError::type_err(
            "select recv on mapped/filtered Stream is unsupported; use Channel or bare stream",
        )),
        _ => Err(RuntimeError::type_err(
            "select recv expects Channel-backed Stream",
        )),
    }
}

pub(super) fn match_values_equal(a: &Value, b: &Value) -> bool {
    use crate::enum_variant::enum_member_numeric_value;

    match (a, b) {
        (Value::None, Value::None) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Num(x), Value::Num(y)) => x.cmp_num(y) == std::cmp::Ordering::Equal,
        (Value::Text(x), Value::Text(y)) => x == y,
        (Value::EnumMember(x), Value::EnumMember(y)) => {
            std::sync::Arc::ptr_eq(&x.def, &y.def) && x.member_index == y.member_index
        }
        (Value::EnumMember(m), Value::Num(n)) | (Value::Num(n), Value::EnumMember(m)) => {
            enum_member_numeric_value(m).eq_num(n)
        }
        _ => a.eq(b).unwrap_or(false),
    }
}

pub(super) fn value_key_to_display(k: &ValueKey) -> String {
    match k {
        ValueKey::Bool(b) => b.to_string(),
        ValueKey::NumInt(n) => n.to_string(),
        ValueKey::NumRat(n, d) => format!("{n}/{d}"),
        ValueKey::Text(s) => s.clone(),
        ValueKey::Variant(key) => crate::value::variant_key_to_value(key).display_string(),
    }
}

pub(super) fn specialize_generic_runtime(
    vm: &mut Vm,
    template: &crate::opcode::GenericFunctionTemplate,
    type_args: Vec<Value>,
) -> Result<Arc<FunctionObject>> {
    let ctx = crate::protocol::TypeCheckContext::from_vm(vm);
    let mut cache: HashMap<String, Arc<FunctionObject>> =
        vm.functions.snapshot_map().into_iter().collect();
    let func = crate::codegen::Generator::specialize_generic_template(
        template, &type_args, &ctx, &mut cache,
    )?;
    vm.functions.with_mut(|m| {
        for (k, v) in cache {
            m.entry(k).or_insert(v);
        }
    });
    Ok(func)
}

pub(super) fn infer_generic_type_args_from_values(
    vm: &Vm,
    template: &crate::opcode::GenericFunctionTemplate,
    args: &[Value],
    kwargs: &DictMap,
) -> Result<Vec<Value>> {
    use crate::ast::ExprKind;
    let mut inferred: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for (index, param) in template.params.iter().enumerate() {
        let Some(arg) = args
            .get(index)
            .or_else(|| kwargs.get(&ValueKey::Text(param.name.clone())))
        else {
            continue;
        };
        let Some(ty_expr) = &param.type_expr else {
            continue;
        };
        let ExprKind::Var(name) = &ty_expr.kind else {
            continue;
        };
        if !template.type_params.iter().any(|(p, _)| p == name) {
            continue;
        }
        let ty = types::value_to_type_value(vm, arg);
        if let Some(prev) = inferred.get(name) {
            if !types::type_values_equal(prev, &ty) {
                return Err(RuntimeError::msg(format!(
                    "conflicting inferences for type parameter `{name}` at call to `{}`",
                    template.name
                )));
            }
        } else {
            inferred.insert(name.clone(), ty);
        }
    }
    if inferred.is_empty() && template.type_params.len() == 1 && !args.is_empty() {
        inferred.insert(
            template.type_params[0].0.clone(),
            types::value_to_type_value(vm, &args[0]),
        );
    }
    let mut out = Vec::with_capacity(template.type_params.len());
    for (name, _) in &template.type_params {
        match inferred.get(name) {
            Some(v) => out.push(v.clone()),
            None => {
                return Err(RuntimeError::msg(format!(
                    "cannot infer {} type parameter(s) for `{}`; use {}[...](...)",
                    template.type_params.len(),
                    template.name,
                    template.name
                )));
            }
        }
    }
    Ok(out)
}

pub(super) fn type_args_from_runtime_index(idx: &Value) -> Result<Vec<Value>> {
    types::type_index_operand_to_args(idx)
}

// Keep foreign truth protocols in the existing cold path used by user structs.
#[inline(always)]
pub(super) fn uses_truth_protocol(value: &Value) -> bool {
    match value {
        Value::Struct(_) => true,
        #[cfg(feature = "python")]
        Value::Python(_) => true,
        _ => false,
    }
}
