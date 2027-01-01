//! `std.func` 函数式组合辅助。

use crate::Result;
use crate::shared::Shared;
use crate::value::{ModuleObject, Value};
use crate::vm::Vm;

use super::iter::{func_filter, func_map, func_zip, materialize_iter};
use super::{builtin, expect_arity, expect_function, submodule};

pub(super) fn build_functional_module() -> Shared<ModuleObject> {
    submodule(
        "functional",
        &[
            ("map", builtin(func_map)),
            ("filter", builtin(func_filter)),
            // 规范入口是 `std.iter.zip`；此处保留为兼容别名（docs/user/syntax.md 有说明）。
            ("zip", builtin(func_zip)),
            ("reduce", builtin(func_reduce)),
            ("compose", builtin(func_compose)),
            ("partial", builtin(func_partial)),
            ("identity", builtin(func_identity)),
            ("const", builtin(func_const)),
            ("flip", builtin(func_flip)),
        ],
    )
}

fn func_reduce(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() < 2 {
        return Err(crate::error::RuntimeError::type_err(
            "reduce requires at least 2 arguments",
        ));
    }
    let func = expect_function("reduce", args, 0)?;
    let items = materialize_iter(vm, &args[1])?;
    let mut acc = args.get(2).cloned().unwrap_or(Value::None);
    for item in items {
        acc = vm.call_user_function(func.clone(), vec![acc, item])?;
    }
    Ok(acc)
}

fn func_compose(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("compose", args, 2)?;
    let f = expect_function("compose", args, 0)?;
    let g = expect_function("compose", args, 1)?;
    Ok(Value::builtin("compose", move |vm, call_args| {
        let mid = vm.call_user_function(g.clone(), call_args.to_vec())?;
        vm.call_user_function(f.clone(), vec![mid])
    }))
}

fn func_partial(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() < 2 {
        return Err(crate::error::RuntimeError::type_err(
            "partial requires at least 2 arguments",
        ));
    }
    let func = expect_function("partial", args, 0)?;
    let bound: Vec<Value> = args[1..].to_vec();
    Ok(Value::builtin("partial", move |vm, call_args| {
        let mut full = bound.clone();
        full.extend_from_slice(call_args);
        vm.call_user_function(func.clone(), full)
    }))
}

fn func_identity(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("identity", args, 1)?;
    Ok(args[0].clone())
}

fn func_const(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("const", args, 1)?;
    let x = args[0].clone();
    Ok(Value::builtin("const", move |_vm, _args| Ok(x.clone())))
}

fn func_flip(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let func = expect_function("flip", args, 0)?;
    Ok(Value::builtin("flip", move |vm, call_args| {
        if call_args.len() < 2 {
            return Err(crate::error::RuntimeError::type_err(
                "flipped function requires at least 2 arguments",
            ));
        }
        let mut full = call_args.to_vec();
        full.swap(0, 1);
        vm.call_user_function(func.clone(), full)
    }))
}
