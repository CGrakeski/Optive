//! `std.iter`：迭代器与 map/filter/zip。

use crate::Result;
use crate::value::{IteratorKind, IteratorState, ModuleObject, Num, Value, ValueKey};
use crate::vm::Vm;

use crate::shared::Shared;

use super::{builtin, expect_arity, expect_function, expect_int, submodule};

pub(super) fn build_iter_module() -> Shared<ModuleObject> {
    submodule(
        "iter",
        &[
            ("iter", builtin(iter_iter)),
            ("next", builtin(iter_next)),
            ("to_list", builtin(iter_to_list)),
            ("to_set", builtin(iter_to_set)),
            ("enumerate", builtin(iter_enumerate)),
            ("chain", builtin(iter_chain)),
            ("map", builtin(func_map)),
            ("filter", builtin(func_filter)),
            ("zip", builtin(func_zip)),
            ("take", builtin(iter_take)),
            ("skip", builtin(iter_skip)),
            ("drop", builtin(iter_skip)),
            ("fold", builtin(iter_fold)),
            ("count", builtin(iter_count)),
            ("find", builtin(iter_find)),
            ("any", builtin(iter_any)),
            ("all", builtin(iter_all)),
            ("repeat", builtin(iter_repeat)),
            ("cycle", builtin(iter_cycle)),
        ],
    )
}

pub(super) fn iter_iter(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("iter", args, 1)?;
    Ok(Value::Iterator(vm.to_iterator_shared(&args[0])?))
}

pub(super) fn iter_to_list(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    super::expect_arity("to_list", args, 1)?;
    Ok(Value::List(Shared::new(materialize_iter(vm, &args[0])?)))
}

pub(super) fn iter_to_set(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    super::expect_arity("to_set", args, 1)?;
    let mut set = crate::value::SetMap::new();
    for item in materialize_iter(vm, &args[0])? {
        set.insert(ValueKey::from_value(&item)?);
    }
    Ok(Value::Set(Shared::new(set)))
}

pub(super) fn iter_enumerate(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    super::expect_arity("enumerate", args, 1)?;
    let source = value_to_iterator_rc(vm, &args[0])?;
    // 跟踪源游标；enumerate 包装自身也需可被 GC 看见。
    vm.gc.track_iter(&source);
    let it = Shared::new(IteratorState {
        kind: IteratorKind::Enumerate { index: 0, source },
    });
    vm.gc.track_iter(&it);
    Ok(Value::Iterator(it))
}

pub(super) fn iter_chain(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.is_empty() {
        return Err(crate::error::RuntimeError::type_err(
            "chain requires at least 1 argument",
        ));
    }
    let mut sources = Vec::with_capacity(args.len());
    for arg in args {
        let src = value_to_iterator_rc(vm, arg)?;
        vm.gc.track_iter(&src);
        sources.push(src);
    }
    let it = Shared::new(IteratorState {
        kind: IteratorKind::Chain {
            sources,
            current: 0,
        },
    });
    vm.gc.track_iter(&it);
    Ok(Value::Iterator(it))
}

pub(super) fn iter_take(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    super::expect_arity("take", args, 2)?;
    let n = expect_int("take", args, 1)?.max(0) as usize;
    let source = value_to_iterator_rc(vm, &args[0])?;
    vm.gc.track_iter(&source);
    let it = Shared::new(IteratorState {
        kind: IteratorKind::Take {
            remaining: n,
            source,
        },
    });
    vm.gc.track_iter(&it);
    Ok(Value::Iterator(it))
}

pub(super) fn iter_skip(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    super::expect_arity("skip", args, 2)?;
    let n = expect_int("skip", args, 1)?.max(0) as usize;
    let source = value_to_iterator_rc(vm, &args[0])?;
    vm.gc.track_iter(&source);
    let it = Shared::new(IteratorState {
        kind: IteratorKind::Skip {
            remaining: n,
            source,
        },
    });
    vm.gc.track_iter(&it);
    Ok(Value::Iterator(it))
}

pub(super) fn iter_next(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.is_empty() {
        return Err(crate::error::RuntimeError::type_err(
            "next requires an iterator",
        ));
    }
    let state = value_to_iterator_rc(vm, &args[0])?;
    match vm.advance_iterator(&state)? {
        Some(v) => Ok(v),
        None => {
            if args.len() >= 2 {
                Ok(args[1].clone())
            } else {
                let exc =
                    crate::exceptions::make_exception(vm, "StopIteration", "iterator exhausted")?;
                vm.throw_value(exc)?;
                Ok(Value::None)
            }
        }
    }
}

pub(super) fn iter_fold(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 3 {
        return Err(crate::error::RuntimeError::type_err(
            "fold requires 3 arguments (iterable, initial, callable)",
        ));
    }
    let func = expect_callback_last(
        "fold",
        args,
        2,
        0,
        "fold(iterable, initial, callable)",
        "fold(callable, initial, iterable)",
    )?;
    let mut acc = args[1].clone();
    let state = value_to_iterator_rc(vm, &args[0])?;
    while let Some(item) = vm.advance_iterator(&state)? {
        acc = vm.call_user_function(func.clone(), vec![acc, item])?;
    }
    Ok(acc)
}

pub(super) fn iter_repeat(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.is_empty() || args.len() > 2 {
        return Err(crate::error::RuntimeError::type_err(
            "repeat requires 1 or 2 arguments (value[, n])",
        ));
    }
    let value = args[0].clone();
    let remaining = if args.len() == 2 {
        Some(expect_int("repeat", args, 1)?.max(0) as usize)
    } else {
        None
    };
    Ok(Value::Iterator(Shared::new(IteratorState {
        kind: IteratorKind::Repeat { value, remaining },
    })))
}

pub(super) fn iter_cycle(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    super::expect_arity("cycle", args, 1)?;
    // cycle 需要可回放的有限序列，因此物化源一次。
    let items = materialize_iter(vm, &args[0])?;
    Ok(Value::Iterator(Shared::new(IteratorState {
        kind: IteratorKind::Cycle { items, index: 0 },
    })))
}

pub(super) fn iter_count(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    super::expect_arity("count", args, 1)?;
    let state = value_to_iterator_rc(vm, &args[0])?;
    let mut n = 0i64;
    while vm.advance_iterator(&state)?.is_some() {
        n = n.saturating_add(1);
    }
    Ok(Value::Num(Num::Small(n)))
}

pub(super) fn iter_find(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 2 {
        return Err(crate::error::RuntimeError::type_err(
            "find requires 2 arguments (iterable, predicate)",
        ));
    }
    let pred = expect_function("find", args, 1)?;
    let state = value_to_iterator_rc(vm, &args[0])?;
    while let Some(item) = vm.advance_iterator(&state)? {
        if vm
            .call_user_function(pred.clone(), vec![item.clone()])?
            .is_truthy()
        {
            return Ok(item);
        }
    }
    Ok(Value::None)
}

pub(super) fn iter_any(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 2 {
        return Err(crate::error::RuntimeError::type_err(
            "any requires 2 arguments (iterable, predicate)",
        ));
    }
    let pred = expect_function("any", args, 1)?;
    let state = value_to_iterator_rc(vm, &args[0])?;
    while let Some(item) = vm.advance_iterator(&state)? {
        if vm.call_user_function(pred.clone(), vec![item])?.is_truthy() {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

pub(super) fn iter_all(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 2 {
        return Err(crate::error::RuntimeError::type_err(
            "all requires 2 arguments (iterable, predicate)",
        ));
    }
    let pred = expect_function("all", args, 1)?;
    let state = value_to_iterator_rc(vm, &args[0])?;
    while let Some(item) = vm.advance_iterator(&state)? {
        if !vm.call_user_function(pred.clone(), vec![item])?.is_truthy() {
            return Ok(Value::Bool(false));
        }
    }
    Ok(Value::Bool(true))
}

pub(super) fn materialize_iter(vm: &mut Vm, v: &Value) -> Result<Vec<Value>> {
    let state = vm.to_iterator_shared(v)?;
    let mut out = Vec::new();
    while let Some(item) = vm.advance_iterator(&state)? {
        out.push(item);
    }
    Ok(out)
}

pub(super) fn value_to_iterator_rc(vm: &mut Vm, v: &Value) -> Result<Shared<IteratorState>> {
    vm.to_iterator_shared(v)
}

pub(super) fn func_map(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    super::expect_arity("map", args, 2)?;
    let func = expect_callback_last(
        "map",
        args,
        1,
        0,
        "map(iterable, callable)",
        "map(callable, iterable)",
    )?;
    let source = value_to_iterator_rc(vm, &args[0])?;
    Ok(Value::Iterator(Shared::new(IteratorState {
        kind: IteratorKind::Map { func, source },
    })))
}

pub(super) fn func_filter(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    super::expect_arity("filter", args, 2)?;
    let pred = expect_callback_last(
        "filter",
        args,
        1,
        0,
        "filter(iterable, callable)",
        "filter(callable, iterable)",
    )?;
    let source = value_to_iterator_rc(vm, &args[0])?;
    Ok(Value::Iterator(Shared::new(IteratorState {
        kind: IteratorKind::Filter { func: pred, source },
    })))
}

/// 统一“数据在前、回调在后”的参数契约。
///
/// 回调位置不是函数、但数据位置是函数时，几乎可以确定调用方仍在使用旧的
/// callable-first 顺序；此时明确报 TypeError 并提示新的参数顺序。
fn expect_callback_last(
    name: &str,
    args: &[Value],
    callable_idx: usize,
    data_idx: usize,
    expected: &str,
    old_order: &str,
) -> Result<std::sync::Arc<crate::opcode::FunctionObject>> {
    match args.get(callable_idx) {
        Some(Value::Function(func)) => Ok(func.clone()),
        _ => {
            if matches!(args.get(data_idx), Some(Value::Function(_))) {
                return Err(crate::error::RuntimeError::type_err(format!(
                    "{name} argument order is wrong: expected {expected} (data first, callable last); old {old_order} order is no longer supported"
                )));
            }
            expect_function(name, args, callable_idx).map_err(|_| {
                crate::error::RuntimeError::type_err(format!(
                    "{name}: callable must be a function; expected {expected} (data first, callable last)"
                ))
            })
        }
    }
}

pub(super) fn func_zip(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() < 2 {
        return Err(crate::error::RuntimeError::type_err(
            "zip requires at least 2 arguments",
        ));
    }
    vm.zip_iterables(args.to_vec())
}
