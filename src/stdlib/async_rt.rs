//! `std.async` / `std.sync` 任务、通道与同步封装。

use std::collections::HashMap;

use crate::shared::Shared;
use crate::value::{IteratorKind, IteratorState, ModuleObject, Num, Value};
use crate::vm::Vm;
use crate::Result;

use super::iter::materialize_iter;
use super::{builtin, expect_function, exports, submodule};

pub(super) fn build_sync_module() -> Shared<ModuleObject> {
    let atomic = submodule(
        "Atomic",
        &[
            ("num", builtin(sync_atomic_num)),
            ("bool", builtin(sync_atomic_bool)),
        ],
    );
    Shared::new(ModuleObject {
        name: "sync".into(),
        exports: exports(&[
            ("Channel", Value::type_ref("Channel")),
            ("Mutex", Value::type_ref("Mutex")),
            ("RWMutex", Value::type_ref("RWMutex")),
            ("RwLock", Value::type_ref("RWMutex")),
            ("WaitGroup", Value::type_ref("WaitGroup")),
            ("Semaphore", Value::type_ref("Semaphore")),
            ("Once", Value::type_ref("Once")),
            ("Barrier", Value::type_ref("Barrier")),
            ("Cond", Value::type_ref("Cond")),
            ("Atomic", Value::Module(atomic)),
            ("yield", builtin(sync_yield)),
        ]),
        children: HashMap::new(),
        is_user: false,
        live_globals: None,
        ..Default::default()
    })
}

pub(super) fn build_async_module() -> Shared<ModuleObject> {
    submodule(
        "async",
        &[
            ("taskgroup", builtin(async_taskgroup)),
            ("gather", builtin(async_gather)),
            ("join_all", builtin(async_join_all)),
            ("race", builtin(async_race)),
            ("with_timeout", builtin(async_with_timeout)),
            ("par_map", builtin(async_par_map)),
            ("par_each", builtin(async_par_each)),
            ("workers", builtin(async_workers)),
            ("Stream", Value::type_ref("Stream")),
            ("stream", builtin(async_stream_new)),
            ("stream_of", builtin(async_stream_of)),
            ("stream_from_gen", builtin(async_stream_from_gen)),
            ("stream_map", builtin(async_stream_map)),
            ("stream_filter", builtin(async_stream_filter)),
            ("stream_take", builtin(async_stream_take)),
        ],
    )
}

fn async_taskgroup(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    crate::concurrency::construct_taskgroup(args)
}

fn async_with_timeout(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    crate::concurrency::construct_timeout_ctx(args)
}

fn async_gather(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let items = task_list_arg("gather", args)?;
    vm.await_tasks_gather(&items)
}

fn async_join_all(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let items = task_list_arg("join_all", args)?;
    vm.await_tasks_join_all(&items)
}

fn task_list_arg(name: &str, args: &[Value]) -> Result<Vec<Value>> {
    if args.len() != 1 {
        return Err(crate::error::RuntimeError::type_err(format!(
            "{name} requires 1 list argument"
        )));
    }
    match &args[0] {
        Value::List(list) => Ok(list.borrow().clone()),
        Value::Tuple(t) => Ok(t.iter().cloned().collect()),
        _ => Err(crate::error::RuntimeError::type_err(format!(
            "{name} expects a list of tasks"
        ))),
    }
}

fn async_race(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 1 {
        return Err(crate::error::RuntimeError::type_err(
            "race requires 1 list argument",
        ));
    }
    let items = match &args[0] {
        Value::List(list) => list.borrow().clone(),
        Value::Tuple(t) => t.iter().cloned().collect(),
        _ => {
            return Err(crate::error::RuntimeError::type_err(
                "race expects a list of tasks",
            ))
        }
    };
    if items.is_empty() {
        return Err(crate::error::RuntimeError::value_err(
            "race requires a non-empty list",
        ));
    }
    use crate::value::TaskState;
    let cancel_losers = |vm: &mut Vm, winner: &Value| {
        for item in &items {
            if let Value::Task(task) = item {
                if let Value::Task(w) = winner {
                    if Shared::ptr_eq(task, w) {
                        continue;
                    }
                }
                vm.cancel_task(task);
            }
        }
    };
    loop {
        let mut any_open = false;
        for item in &items {
            match item {
                Value::Task(task) => match task.borrow().state.clone() {
                    TaskState::Done(v) => {
                        cancel_losers(vm, item);
                        return Ok(v);
                    }
                    TaskState::Failed(e) => {
                        cancel_losers(vm, item);
                        vm.throw_value(e)?;
                        return Ok(Value::None);
                    }
                    TaskState::Pending { .. } | TaskState::Suspended => {
                        any_open = true;
                        vm.ensure_task_runnable(task);
                    }
                    TaskState::Running => {
                        any_open = true;
                    }
                },
                other => {
                    cancel_losers(vm, item);
                    return Ok(other.clone());
                }
            }
        }
        if !any_open {
            return Err(crate::error::RuntimeError::msg(
                "race: internal error, no open tasks",
            ));
        }
        vm.wait_or_deadlock("race blocked")?;
        if vm.block_suspend {
            return Ok(Value::None);
        }
    }
}

fn async_par_map(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 2 {
        return Err(crate::error::RuntimeError::type_err(
            "par_map requires 2 arguments (iterable, callable)",
        ));
    }
    let items = materialize_iter(vm, &args[0])?;
    let f = args[1].clone();
    let mut tasks = Vec::with_capacity(items.len());
    for item in items {
        tasks.push(vm.spawn_task(f.clone(), vec![item]));
    }
    async_gather(vm, &[Value::List(Shared::new(tasks))])
}

fn async_par_each(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 2 {
        return Err(crate::error::RuntimeError::type_err(
            "par_each requires 2 arguments (iterable, callable)",
        ));
    }
    let _ = async_par_map(vm, args)?;
    if vm.block_suspend {
        return Ok(Value::None);
    }
    Ok(Value::None)
}

fn async_workers(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if !args.is_empty() {
        return Err(crate::error::RuntimeError::type_err(
            "workers takes no arguments",
        ));
    }
    Ok(Value::Num(Num::Small(vm.mn.worker_count() as i64)))
}

fn async_stream_new(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    crate::concurrency::construct_stream(args)
}

/// `stream_of(xs)`：物化为拉取 Stream（按 `next` / `for-in` 消费，无后台推送竞态）。
fn async_stream_of(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 1 {
        return Err(crate::error::RuntimeError::type_err(
            "stream_of requires 1 iterable argument",
        ));
    }
    let items = materialize_iter(vm, &args[0])?;
    Ok(crate::concurrency::stream_from_iterator(Shared::new(
        IteratorState::from_list(items),
    )))
}

/// `stream_from_gen(g)`：按需从生成器/`Iterator` 拉取（不先物化全集）。
///
/// `g` 可为：
/// - 无参 `gen` 函数（自动调用得到 iterator）
/// - 已启动的 generator iterator（如 `count()`）
/// - 其它可迭代对象
fn async_stream_from_gen(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 1 {
        return Err(crate::error::RuntimeError::type_err(
            "stream_from_gen requires 1 iterable/generator argument",
        ));
    }
    let source = match &args[0] {
        Value::Function(f) if f.is_generator() => {
            // 无参 gen：`stream_from_gen(count)` ≡ `stream_from_gen(count())`
            vm.call_user_function(f.clone(), vec![])?
        }
        other => other.clone(),
    };
    let iter = vm.to_iterator_shared(&source)?;
    Ok(crate::concurrency::stream_from_iterator(iter))
}

fn async_stream_map(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 2 {
        return Err(crate::error::RuntimeError::type_err(
            "stream_map(stream, f) requires 2 arguments",
        ));
    }
    let func = expect_function("stream_map", args, 1)?;
    let source = vm.to_iterator_shared(&args[0])?;
    Ok(crate::concurrency::stream_from_iterator(Shared::new(
        IteratorState {
            kind: IteratorKind::Map { func, source },
        },
    )))
}

fn async_stream_filter(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 2 {
        return Err(crate::error::RuntimeError::type_err(
            "stream_filter(stream, pred) requires 2 arguments",
        ));
    }
    let pred = expect_function("stream_filter", args, 1)?;
    let source = vm.to_iterator_shared(&args[0])?;
    Ok(crate::concurrency::stream_from_iterator(Shared::new(
        IteratorState {
            kind: IteratorKind::Filter { func: pred, source },
        },
    )))
}

fn async_stream_take(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 2 {
        return Err(crate::error::RuntimeError::type_err(
            "stream_take(stream, n) requires 2 arguments",
        ));
    }
    let n = crate::value::expect_i64("stream_take n", &args[1])?;
    if n < 0 {
        return Err(crate::error::RuntimeError::type_err(
            "stream_take n must be non-negative",
        ));
    }
    let source = vm.to_iterator_shared(&args[0])?;
    Ok(crate::concurrency::stream_from_iterator(Shared::new(
        IteratorState {
            kind: IteratorKind::Take {
                remaining: n as usize,
                source,
            },
        },
    )))
}

fn sync_atomic_num(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    crate::concurrency::construct_atomic_num(args)
}

fn sync_atomic_bool(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    crate::concurrency::construct_atomic_bool(args)
}

/// `std.sync.yield()`：主动让出当前 fiber，给其它就绪 fiber 一个运行机会。
fn sync_yield(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if !args.is_empty() {
        return Err(crate::error::RuntimeError::type_err(
            "yield requires 0 arguments",
        ));
    }
    vm.request_cooperative_yield();
    Ok(Value::None)
}
