//! 类型形式表：`List[T]`、`Union[...]`、`Maybe[T]`、`Tuple[...]` 等的匹配距离、
//! 接受判定、泛型推断与蕴含关系。

use std::collections::HashMap;

use crate::value::Value;
use crate::vm::Vm;

use super::names;

fn literal_accepts(_vm: &Vm, val: &Value, params: &[Value]) -> bool {
    params.iter().any(|p| {
        let Value::TypeRef(enc) = p else {
            return false;
        };
        if enc == "__lit_none" {
            return matches!(val, Value::None);
        }
        if let Some(rest) = enc.strip_prefix("__lit_text:") {
            return matches!(val, Value::Text(t) if t == rest);
        }
        if let Some(rest) = enc.strip_prefix("__lit_bool:") {
            return matches!(
                (rest, val),
                ("true", Value::Bool(true)) | ("false", Value::Bool(false))
            );
        }
        if let Some(rest) = enc.strip_prefix("__lit_num:") {
            return matches!(val, Value::Num(n) if n.to_string() == rest);
        }
        false
    })
}

fn literal_match_distance(vm: &Vm, val: &Value, params: &[Value]) -> Option<usize> {
    if literal_accepts(vm, val, params) {
        Some(0)
    } else {
        None
    }
}

fn dict_accepts(vm: &Vm, val: &Value, params: &[Value]) -> bool {
    let [kty, vty] = params else {
        return false;
    };
    let Value::Dict(d) = val else {
        return false;
    };
    d.borrow().iter().all(|(k, v)| {
        let kv = crate::value::value_key_to_value(k);
        crate::types::value_accepts(vm, &kv, kty) && crate::types::value_accepts(vm, v, vty)
    })
}

fn dict_match_distance(vm: &Vm, val: &Value, params: &[Value]) -> Option<usize> {
    let [kty, vty] = params else {
        return None;
    };
    let Value::Dict(d) = val else {
        return None;
    };
    let mut score = 0usize;
    for (k, v) in d.borrow().iter() {
        let kv = crate::value::value_key_to_value(k);
        score += crate::types::type_value_match_distance(vm, &kv, kty)?;
        score += crate::types::type_value_match_distance(vm, v, vty)?;
    }
    Some(score)
}

fn set_accepts(vm: &Vm, val: &Value, params: &[Value]) -> bool {
    let [elem] = params else {
        return false;
    };
    let Value::Set(s) = val else {
        return false;
    };
    s.borrow()
        .iter()
        .all(|k| crate::types::value_accepts(vm, &crate::value::value_key_to_value(k), elem))
}

fn set_match_distance(vm: &Vm, val: &Value, params: &[Value]) -> Option<usize> {
    let [elem] = params else {
        return None;
    };
    let Value::Set(s) = val else {
        return None;
    };
    let mut score = 0usize;
    for k in s.borrow().iter() {
        score += crate::types::type_value_match_distance(
            vm,
            &crate::value::value_key_to_value(k),
            elem,
        )?;
    }
    Some(score)
}

type TypeFormMatch = fn(&Vm, &Value, &[Value]) -> Option<usize>;
type TypeFormAccepts = fn(&Vm, &Value, &[Value]) -> bool;
type TypeFormInfer = fn(&Value, &Value, &mut HashMap<String, Value>) -> bool;
type TypeFormImplies = fn(&Vm, &Value, &Value) -> bool;

struct TypeFormEntry {
    match_distance: TypeFormMatch,
    accepts: TypeFormAccepts,
    infer: Option<TypeFormInfer>,
    implies: Option<TypeFormImplies>,
}

fn list_match_distance(vm: &Vm, val: &Value, params: &[Value]) -> Option<usize> {
    let [elem] = params else {
        return None;
    };
    let Value::List(lst) = val else {
        return None;
    };
    let mut score = 0usize;
    for item in lst.borrow().iter() {
        score += crate::types::type_value_match_distance(vm, item, elem)?;
    }
    Some(score)
}

fn list_accepts(vm: &Vm, val: &Value, params: &[Value]) -> bool {
    let [elem] = params else {
        return false;
    };
    let Value::List(lst) = val else {
        return false;
    };
    lst.borrow()
        .iter()
        .all(|item| crate::types::value_accepts(vm, item, elem))
}

fn list_infer(field_ty: &Value, val_ty: &Value, inferred: &mut HashMap<String, Value>) -> bool {
    let Value::TypeSpec(field) = field_ty else {
        return false;
    };
    if field.name != names::LIST || field.args.len() != 1 {
        return false;
    }
    let Value::TypeSpec(val) = val_ty else {
        return false;
    };
    if val.name != names::LIST || val.args.len() != 1 {
        return false;
    }
    crate::types::infer_from_field_type_inner(&field.args[0], &val.args[0], inferred)
}

fn union_match_distance(vm: &Vm, val: &Value, params: &[Value]) -> Option<usize> {
    params
        .iter()
        .filter_map(|p| crate::types::type_value_match_distance(vm, val, p))
        .min()
}

fn union_accepts(vm: &Vm, val: &Value, params: &[Value]) -> bool {
    params
        .iter()
        .any(|p| crate::types::value_accepts(vm, val, p))
}

fn maybe_match_distance(vm: &Vm, val: &Value, params: &[Value]) -> Option<usize> {
    let [inner] = params else {
        return None;
    };
    if matches!(val, Value::None) {
        Some(0)
    } else {
        crate::types::type_value_match_distance(vm, val, inner)
    }
}

fn maybe_accepts(vm: &Vm, val: &Value, params: &[Value]) -> bool {
    let [inner] = params else {
        return false;
    };
    matches!(val, Value::None) || crate::types::value_accepts(vm, val, inner)
}

/// `Tuple[T1, T2, ...]` —— 定长异构元组：长度与逐元素类型须匹配。
fn tuple_match_distance(vm: &Vm, val: &Value, params: &[Value]) -> Option<usize> {
    let Value::Tuple(t) = val else { return None };
    if t.len() != params.len() {
        return None;
    }
    let mut sum = 0usize;
    for (v, p) in t.iter().zip(params.iter()) {
        sum += crate::types::type_value_match_distance(vm, v, p)?;
    }
    Some(sum)
}

fn tuple_accepts(vm: &Vm, val: &Value, params: &[Value]) -> bool {
    let Value::Tuple(t) = val else { return false };
    if t.len() != params.len() {
        return false;
    }
    t.iter()
        .zip(params.iter())
        .all(|(v, p)| crate::types::value_accepts(vm, v, p))
}

/// `Callable` —— 任意可调用值（函数/内建/泛型函数）。带参时仅校验可调用性。
fn callable_match_distance(_vm: &Vm, val: &Value, _params: &[Value]) -> Option<usize> {
    is_callable_value(val).then_some(0)
}

const fn callable_accepts(_vm: &Vm, val: &Value, _params: &[Value]) -> bool {
    is_callable_value(val)
}

const fn is_callable_value(val: &Value) -> bool {
    matches!(
        val,
        Value::Function(_) | Value::GenericFunction(_) | Value::Builtin(_)
    )
}

fn variance_implies(vm: &Vm, actual: &Value, bound: &Value, variance: &str) -> bool {
    let Value::TypeSpec(bound_spec) = bound else {
        return false;
    };
    if bound_spec.args.len() != 1 {
        return false;
    }
    match (variance, bound_spec.name.as_str()) {
        ("Covariant", "Covariant") => {
            crate::types::type_value_implies_inner(vm, actual, &bound_spec.args[0])
        }
        ("Contravariant", "Contravariant") => {
            crate::types::type_value_implies_inner(vm, &bound_spec.args[0], actual)
        }
        ("Invariant", "Invariant") => crate::types::type_values_equal(actual, &bound_spec.args[0]),
        _ => false,
    }
}

const fn ptr_form_match_distance(_vm: &Vm, val: &Value, params: &[Value]) -> Option<usize> {
    if params.len() != 1 {
        return None;
    }
    match val {
        Value::Ptr(_) | Value::None => Some(0),
        _ => None,
    }
}

const fn ptr_form_accepts(_vm: &Vm, val: &Value, params: &[Value]) -> bool {
    if params.len() != 1 {
        return false;
    }
    matches!(val, Value::Ptr(_) | Value::None)
}

fn lookup_type_form(name: &str) -> Option<&'static TypeFormEntry> {
    let name = if crate::ptr_registry::is_ptr_type_name(name) {
        names::PTR
    } else {
        name
    };
    static FORMS: &[(&str, TypeFormEntry)] = &[
        (
            names::PTR,
            TypeFormEntry {
                match_distance: ptr_form_match_distance,
                accepts: ptr_form_accepts,
                infer: None,
                implies: None,
            },
        ),
        (
            names::LIST,
            TypeFormEntry {
                match_distance: list_match_distance,
                accepts: list_accepts,
                infer: Some(list_infer),
                implies: None,
            },
        ),
        (
            names::DICT,
            TypeFormEntry {
                match_distance: dict_match_distance,
                accepts: dict_accepts,
                infer: None,
                implies: None,
            },
        ),
        (
            names::SET,
            TypeFormEntry {
                match_distance: set_match_distance,
                accepts: set_accepts,
                infer: None,
                implies: None,
            },
        ),
        (
            "Union",
            TypeFormEntry {
                match_distance: union_match_distance,
                accepts: union_accepts,
                infer: None,
                implies: None,
            },
        ),
        (
            "Maybe",
            TypeFormEntry {
                match_distance: maybe_match_distance,
                accepts: maybe_accepts,
                infer: None,
                implies: None,
            },
        ),
        (
            "Tuple",
            TypeFormEntry {
                match_distance: tuple_match_distance,
                accepts: tuple_accepts,
                infer: None,
                implies: None,
            },
        ),
        (
            "Callable",
            TypeFormEntry {
                match_distance: callable_match_distance,
                accepts: callable_accepts,
                infer: None,
                implies: None,
            },
        ),
        (
            "Literal",
            TypeFormEntry {
                match_distance: literal_match_distance,
                accepts: literal_accepts,
                infer: None,
                implies: None,
            },
        ),
        (
            "Covariant",
            TypeFormEntry {
                match_distance: |vm, val, params| {
                    let [inner] = params else {
                        return None;
                    };
                    crate::types::type_value_match_distance(vm, val, inner)
                },
                accepts: |vm, val, params| {
                    let [inner] = params else {
                        return false;
                    };
                    crate::types::value_accepts(vm, val, inner)
                },
                infer: None,
                implies: Some(|vm, actual, bound| variance_implies(vm, actual, bound, "Covariant")),
            },
        ),
        (
            "Contravariant",
            TypeFormEntry {
                match_distance: |vm, val, params| {
                    let [inner] = params else {
                        return None;
                    };
                    crate::types::type_value_match_distance(vm, val, inner)
                },
                accepts: |vm, val, params| {
                    let [inner] = params else {
                        return false;
                    };
                    crate::types::value_accepts(vm, val, inner)
                },
                infer: None,
                implies: Some(|vm, actual, bound| {
                    variance_implies(vm, actual, bound, "Contravariant")
                }),
            },
        ),
        (
            "Invariant",
            TypeFormEntry {
                match_distance: |vm, val, params| {
                    let [inner] = params else {
                        return None;
                    };
                    crate::types::type_value_match_distance(vm, val, inner)
                },
                accepts: |vm, val, params| {
                    let [inner] = params else {
                        return false;
                    };
                    crate::types::value_accepts(vm, val, inner)
                },
                infer: None,
                implies: Some(|vm, actual, bound| variance_implies(vm, actual, bound, "Invariant")),
            },
        ),
    ];
    FORMS.iter().find(|(n, _)| *n == name).map(|(_, e)| e)
}

#[must_use]
pub fn is_type_form(name: &str) -> bool {
    lookup_type_form(name).is_some()
}

pub fn type_form_match_distance(
    vm: &Vm,
    val: &Value,
    name: &str,
    params: &[Value],
) -> Option<usize> {
    lookup_type_form(name).and_then(|f| (f.match_distance)(vm, val, params))
}

pub fn type_form_accepts(vm: &Vm, val: &Value, name: &str, params: &[Value]) -> bool {
    lookup_type_form(name).is_some_and(|f| (f.accepts)(vm, val, params))
}

pub fn type_form_infer(
    field_ty: &Value,
    val_ty: &Value,
    inferred: &mut HashMap<String, Value>,
) -> bool {
    let Value::TypeSpec(field) = field_ty else {
        return false;
    };
    if let Some(form) = lookup_type_form(&field.name) {
        if let Some(infer) = form.infer {
            return infer(field_ty, val_ty, inferred);
        }
    }
    let other = field.name.as_str();
    let Some(val_name) = crate::types::type_value_base(val_ty) else {
        return false;
    };
    if val_name != other {
        return false;
    }
    if field.args.is_empty() {
        return true;
    }
    let Value::TypeSpec(val) = val_ty else {
        return false;
    };
    val.name == other
        && field.args.len() == val.args.len()
        && field
            .args
            .iter()
            .zip(val.args.iter())
            .all(|(a, b)| crate::types::infer_from_field_type_inner(a, b, inferred))
}

pub fn type_form_implies(vm: &Vm, actual: &Value, bound: &Value) -> Option<bool> {
    let Value::TypeSpec(bound_spec) = bound else {
        return None;
    };
    let form = lookup_type_form(&bound_spec.name)?;
    form.implies.map(|f| f(vm, actual, bound))
}
