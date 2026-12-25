//! `std.decos` 装饰器实现。

use std::collections::{HashMap, VecDeque};

use crate::shared::{Shared, SyncCell};
use crate::value::{ModuleObject, Value, ValueKey};
use crate::vm::Vm;
use crate::Result;

use super::{builtin, expect_arity, expect_function, expect_int, submodule};

fn decos_log(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("log", args, 1)?;
    let inner = expect_function("log", args, 0)?;
    Ok(Value::builtin("log", move |vm, call_args| {
        eprintln!("log: call({})", call_args.len());
        vm.call_user_function(inner.clone(), call_args.to_vec())
    }))
}

fn decos_once(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("once", args, 1)?;
    let inner = expect_function("once", args, 0)?;
    let cached = SyncCell::new(None::<Value>);
    let called = SyncCell::new(false);
    Ok(Value::builtin("once", move |vm, call_args| {
        if *called.borrow() {
            return cached
                .borrow()
                .clone()
                .ok_or_else(|| crate::error::RuntimeError::msg("once: empty cache"));
        }
        let result = vm.call_user_function(inner.clone(), call_args.to_vec())?;
        if vm.nested_user_call_suspended {
            return Ok(result);
        }
        *cached.borrow_mut() = Some(result.clone());
        *called.borrow_mut() = true;
        Ok(result)
    }))
}

fn decos_memoize(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    const MAX_MEMOIZE_ENTRIES: usize = 1024;
    expect_arity("memoize", args, 1)?;
    let inner = expect_function("memoize", args, 0)?;
    let cache = SyncCell::new((
        HashMap::<Vec<ValueKey>, Value>::new(),
        VecDeque::<Vec<ValueKey>>::new(),
    ));
    Ok(Value::builtin("memoize", move |vm, call_args| {
        let key: Vec<ValueKey> = call_args
            .iter()
            .map(ValueKey::from_value)
            .collect::<Result<Vec<_>>>()?;
        if let Some(hit) = cache.borrow().0.get(&key) {
            return Ok(hit.clone());
        }
        let result = vm.call_user_function(inner.clone(), call_args.to_vec())?;
        if vm.nested_user_call_suspended {
            return Ok(result);
        }
        let mut state = cache.borrow_mut();
        if !state.0.contains_key(&key) {
            if state.0.len() >= MAX_MEMOIZE_ENTRIES {
                if let Some(oldest) = state.1.pop_front() {
                    state.0.remove(&oldest);
                }
            }
            state.1.push_back(key.clone());
        }
        state.0.insert(key, result.clone());
        Ok(result)
    }))
}

fn decos_timer(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let inner = expect_function("timer", args, 0)?;
    Ok(Value::builtin("timer", move |vm, call_args| {
        let start = std::time::Instant::now();
        let result = vm.call_user_function(inner.clone(), call_args.to_vec())?;
        eprintln!("timer: {:?}", start.elapsed());
        Ok(result)
    }))
}

fn decos_debug(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let inner = expect_function("debug", args, 0)?;
    Ok(Value::builtin("debug", move |vm, call_args| {
        let preview: Vec<String> = call_args
            .iter()
            .map(crate::runtime::value::Value::print_string)
            .collect();
        eprintln!("debug: call({})", preview.join(", "));
        vm.call_user_function(inner.clone(), call_args.to_vec())
    }))
}

fn decos_retry(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let inner = expect_function("retry", args, 0)?;
    let attempts = if args.len() > 1 {
        let n = expect_int("retry", args, 1)?;
        if n <= 0 {
            return Err(crate::error::RuntimeError::value_err(
                "retry() attempts must be a positive integer",
            ));
        }
        n as usize
    } else {
        3
    };
    Ok(Value::builtin("retry", move |vm, call_args| {
        let mut last_err = None;
        for _ in 0..attempts {
            match vm.call_user_function(inner.clone(), call_args.to_vec()) {
                Ok(v) => return Ok(v),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap_or_else(|| crate::error::RuntimeError::msg("retry failed")))
    }))
}

fn decos_validate(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let pred = expect_function("validate", args, 0)?;
    let inner = if args.len() > 1 {
        Some(expect_function("validate", args, 1)?)
    } else {
        None
    };
    Ok(Value::builtin("validate", move |vm, call_args| {
        let result = if let Some(f) = &inner {
            vm.call_user_function(f.clone(), call_args.to_vec())?
        } else {
            call_args.first().cloned().unwrap_or(Value::None)
        };
        let ok = vm.call_user_function(pred.clone(), vec![result.clone()])?;
        if !ok.is_truthy() {
            return Err(crate::error::RuntimeError::msg("validation failed"));
        }
        Ok(result)
    }))
}

fn decos_catch(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let inner = expect_function("catch", args, 0)?;
    let fallback = if args.len() > 1 {
        Some(expect_function("catch", args, 1)?)
    } else {
        None
    };
    Ok(Value::builtin("catch", move |vm, call_args| {
        match vm.call_user_function(inner.clone(), call_args.to_vec()) {
            Ok(v) => Ok(v),
            Err(_) => {
                if let Some(f) = &fallback {
                    vm.call_user_function(f.clone(), vec![])
                } else {
                    Ok(Value::None)
                }
            }
        }
    }))
}

fn decos_deprecated(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() == 1 {
        if let Ok(inner) = expect_function("deprecated", args, 0) {
            return Ok(Value::builtin("deprecated", move |vm, call_args| {
                eprintln!("[deprecated]");
                vm.call_user_function(inner.clone(), call_args.to_vec())
            }));
        }
        let msg = args[0].print_string();
        return Ok(Value::builtin("deprecated", move |_vm, call_args| {
            let inner = expect_function("deprecated", call_args, 0)?;
            let msg = msg.clone();
            Ok(Value::builtin("deprecated", move |vm, args| {
                eprintln!("[deprecated] {msg}");
                vm.call_user_function(inner.clone(), args.to_vec())
            }))
        }));
    }
    Err(crate::error::RuntimeError::type_err(
        "deprecated requires 1 argument (function or message)",
    ))
}

fn decos_trace(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let inner = expect_function("trace", args, 0)?;
    Ok(Value::builtin("trace", move |vm, call_args| {
        let shown: Vec<String> = call_args
            .iter()
            .map(crate::runtime::value::Value::print_string)
            .collect();
        eprintln!("trace: args={}", shown.join(", "));
        let result = vm.call_user_function(inner.clone(), call_args.to_vec())?;
        eprintln!("trace: => {}", result.print_string());
        Ok(result)
    }))
}

fn decos_singleton(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let factory = expect_function("singleton", args, 0)?;
    let cell = Shared::new(None::<Value>);
    Ok(Value::builtin("singleton", move |vm, _call_args| {
        let mut slot = cell.borrow_mut();
        if let Some(v) = slot.as_ref() {
            return Ok(v.clone());
        }
        let v = vm.call_user_function(factory.clone(), vec![])?;
        *slot = Some(v.clone());
        Ok(v)
    }))
}

/// `std.decos`：常用装饰器。
pub(super) fn build_decos_module() -> Shared<ModuleObject> {
    submodule(
        "decos",
        &[
            ("log", builtin(decos_log)),
            ("once", builtin(decos_once)),
            ("memoize", builtin(decos_memoize)),
            ("timer", builtin(decos_timer)),
            ("debug", builtin(decos_debug)),
            ("retry", builtin(decos_retry)),
            ("validate", builtin(decos_validate)),
            ("catch", builtin(decos_catch)),
            ("deprecated", builtin(decos_deprecated)),
            ("trace", builtin(decos_trace)),
            ("singleton", builtin(decos_singleton)),
        ],
    )
}
