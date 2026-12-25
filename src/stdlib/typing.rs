//! `std.typing` 反射与 isinstance 辅助。

use crate::Result;
use crate::shared::Shared;
use crate::value::{DictMap, ModuleObject, Value, ValueKey};
use crate::vm::Vm;

use super::{builtin, expect_arity, submodule};

pub(super) fn build_typing_module() -> Shared<ModuleObject> {
    fn type_ctor(name: &str) -> Value {
        let name = name.to_string();
        let is_form = crate::type_registry::is_type_form(&name);
        Value::builtin(name.clone(), move |_vm, args| {
            if args.is_empty() {
                if is_form {
                    return Ok(Value::TypeSpec(crate::value::TypeSpecData::new(
                        name.clone(),
                        vec![],
                    )));
                }
                return Ok(Value::type_ref(name.clone()));
            }
            let params: Vec<Value> = args
                .iter()
                .map(crate::type_registry::value_to_type_value_operand)
                .collect();
            Ok(Value::TypeSpec(crate::value::TypeSpecData::new(
                name.clone(),
                params,
            )))
        })
    }
    fn type_ctor_literal() -> Value {
        Value::builtin("Literal", move |_vm, args| {
            if args.is_empty() {
                return Err(crate::error::RuntimeError::type_err(
                    "Literal requires at least 1 argument",
                ));
            }
            let params: Vec<Value> = args
                .iter()
                .map(crate::type_registry::literal_operand_to_type_value)
                .collect::<crate::Result<Vec<_>>>()?;
            Ok(Value::TypeSpec(crate::value::TypeSpecData::new(
                "Literal".to_string(),
                params,
            )))
        })
    }
    submodule(
        "typing",
        &[
            ("Union", type_ctor("Union")),
            ("Maybe", type_ctor("Maybe")),
            ("Optional", type_ctor("Maybe")),
            ("Tuple", type_ctor("Tuple")),
            ("Callable", type_ctor("Callable")),
            ("Covariant", type_ctor("Covariant")),
            ("Contravariant", type_ctor("Contravariant")),
            ("Invariant", type_ctor("Invariant")),
            ("Never", Value::type_ref("Never")),
            ("Literal", type_ctor_literal()),
            ("fields_of", builtin(typing_fields_of)),
            ("protocol_of", builtin(typing_protocol_of)),
            ("isinstance", builtin(typing_isinstance)),
        ],
    )
}

/// `std.typing.fields_of(value | "TypeName")` → 字段名 text 列表（含基类字段）。
fn typing_fields_of(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("fields_of", args, 1)?;
    let def = match &args[0] {
        Value::Struct(s) => Some(s.def.clone()),
        Value::TypeRef(n) | Value::Text(n) => _vm.struct_defs.get(n),
        _ => None,
    };
    let Some(def) = def else {
        return Err(crate::error::RuntimeError::type_err(
            "fields_of expects a struct value or struct type name",
        ));
    };
    Ok(Value::List(Shared::new(
        def.fields.iter().map(|f| Value::Text(f.clone())).collect(),
    )))
}

/// `std.typing.protocol_of("Name")` → `{name, methods, fields}` 或 none（非协议）。
fn typing_protocol_of(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("protocol_of", args, 1)?;
    let name = match &args[0] {
        Value::Text(s) => s.clone(),
        Value::TypeRef(s) => s.clone(),
        _ => {
            return Err(crate::error::RuntimeError::type_err(
                "protocol_of expects a protocol name (text)",
            ));
        }
    };
    let Some(pd) = _vm.protocols.get(&name) else {
        return Ok(Value::None);
    };
    let mut out = DictMap::new();
    out.insert(ValueKey::Text("name".into()), Value::Text(pd.name.clone()));
    out.insert(
        ValueKey::Text("methods".into()),
        Value::List(Shared::new(
            pd.methods.iter().map(|m| Value::Text(m.clone())).collect(),
        )),
    );
    out.insert(
        ValueKey::Text("fields".into()),
        Value::List(Shared::new(
            pd.fields
                .iter()
                .map(|(f, m)| {
                    let mut d = DictMap::new();
                    d.insert(ValueKey::Text("name".into()), Value::Text(f.clone()));
                    d.insert(ValueKey::Text("mutable".into()), Value::Bool(*m));
                    Value::Dict(Shared::new(d))
                })
                .collect(),
        )),
    );
    Ok(Value::Dict(Shared::new(out)))
}

/// `std.typing.isinstance(value, type)` —— 运行时实例检查。
fn typing_isinstance(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("isinstance", args, 2)?;
    let ok = match &args[1] {
        Value::TypeRef(s) | Value::Text(s) => crate::types::instance_is_a(vm, &args[0], s),
        Value::TypeSpec(spec) => {
            let ty = Value::TypeSpec(spec.clone());
            crate::types::value_accepts(vm, &args[0], &ty)
        }
        _ => {
            return Err(crate::error::RuntimeError::type_err(
                "isinstance expects a type handle or TypeSpec",
            ));
        }
    };
    Ok(Value::Bool(ok))
}
