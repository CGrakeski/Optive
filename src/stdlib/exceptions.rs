//! `std.exceptions` 异常层级与链查询。

use crate::Result;
use crate::shared::Shared;
use crate::value::{DictMap, ModuleObject, Value, ValueKey};
use crate::vm::Vm;

use super::{builtin, submodule};

pub(super) fn build_exceptions_module() -> Shared<ModuleObject> {
    submodule(
        "exceptions",
        &[
            ("bases", builtin(exc_bases)),
            ("chain", builtin(exc_chain)),
            ("tree", builtin(exc_tree)),
        ],
    )
}

fn exc_bases(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let name = match args.first() {
        Some(Value::Text(s)) => s.as_str(),
        _ => {
            return Err(crate::error::RuntimeError::type_err(
                "bases requires exception type name",
            ));
        }
    };
    Ok(match crate::exceptions::direct_base(vm, name) {
        Some(base) => Value::Text(base),
        None => Value::None,
    })
}

fn exc_chain(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let name = match args.first() {
        Some(Value::Text(s)) => s.as_str(),
        _ => {
            return Err(crate::error::RuntimeError::type_err(
                "chain requires exception type name",
            ));
        }
    };
    let chain: Vec<Value> = crate::exceptions::inheritance_chain(vm, name)
        .into_iter()
        .map(Value::Text)
        .collect();
    Ok(Value::List(Shared::new(chain)))
}

fn exc_tree(_vm: &mut Vm, _args: &[Value]) -> Result<Value> {
    let mut out = DictMap::new();
    for (kind, base) in crate::exceptions::exception_hierarchy() {
        out.insert(
            ValueKey::Text(kind.type_name().to_string()),
            base.map_or(Value::None, |b| Value::Text(b.type_name().to_string())),
        );
    }
    Ok(Value::Dict(Shared::new(out)))
}
