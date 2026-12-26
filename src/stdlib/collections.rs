use num_bigint::BigInt;
use std::sync::Arc;

use super::{builtin, expect_arity, expect_function, expect_int, materialize_iter, submodule};
use crate::Result;
use crate::shared::Shared;
use crate::value::{DictMap, IteratorState, ModuleObject, Num, Value, ValueKey};
use crate::vm::Vm;

pub(super) fn build_collections_module() -> Shared<ModuleObject> {
    submodule(
        "collections",
        &[
            ("sorted", builtin(coll_sorted)),
            ("reversed", builtin(coll_reversed)),
            ("min", builtin(coll_min)),
            ("max", builtin(coll_max)),
            ("sum", builtin(coll_sum)),
            ("all", builtin(coll_all)),
            ("any", builtin(coll_any)),
            ("unique", builtin(coll_unique)),
            ("first", builtin(coll_first)),
            ("last", builtin(coll_last)),
            ("nth", builtin(coll_nth)),
            ("flatten", builtin(coll_flatten)),
            ("chunk", builtin(coll_chunk)),
            ("count", builtin(coll_count)),
            ("group_by", builtin(coll_group_by)),
            ("counter", builtin(coll_counter)),
            ("partition", builtin(coll_partition)),
            ("window", builtin(coll_window)),
        ],
    )
}

fn coll_counter(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("counter", args, 1)?;
    let mut out = DictMap::new();
    for item in materialize_iter(vm, &args[0])? {
        let key = ValueKey::from_value(&item)?;
        let next = match out.get(&key) {
            Some(Value::Num(n)) => n.to_i64().unwrap_or(0) + 1,
            _ => 1,
        };
        out.insert(key, Value::Num(Num::Small(next)));
    }
    Ok(Value::Dict(Shared::new(out)))
}

fn coll_partition(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 2 {
        return Err(crate::error::RuntimeError::type_err(
            "partition requires (items, predicate)",
        ));
    }
    let predicate = expect_function("partition", args, 1)?;
    let mut yes = Vec::new();
    let mut no = Vec::new();
    for item in materialize_iter(vm, &args[0])? {
        if vm
            .call_user_function(predicate.clone(), vec![item.clone()])?
            .is_truthy()
        {
            yes.push(item);
        } else {
            no.push(item);
        }
    }
    Ok(Value::Tuple(Arc::from(vec![
        Value::List(Shared::new(yes)),
        Value::List(Shared::new(no)),
    ])))
}

fn coll_window(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if !(2..=3).contains(&args.len()) {
        return Err(crate::error::RuntimeError::type_err(
            "window requires (items, size, step?)",
        ));
    }
    let items = materialize_iter(vm, &args[0])?;
    let size = expect_int("window", args, 1)?;
    let step = if args.len() == 3 {
        expect_int("window", args, 2)?
    } else {
        1
    };
    if size <= 0 || step <= 0 {
        return Err(crate::error::RuntimeError::value_err(
            "window size and step must be positive",
        ));
    }
    let (size, step) = (size as usize, step as usize);
    let mut out = Vec::new();
    let mut start = 0;
    while start + size <= items.len() {
        out.push(Value::List(Shared::new(
            items[start..start + size].to_vec(),
        )));
        start += step;
    }
    Ok(Value::List(Shared::new(out)))
}

/// 预计算的排序键：数字保留精确有理数（按数值比较），其余按显示串。
/// 同时保留显示串，使「数字 vs 非数字」的混合比较与历史语义一致。
struct SortKey {
    numeric: Option<num_rational::BigRational>,
    text: String,
}

impl SortKey {
    fn of(value: &Value) -> Self {
        match value {
            Value::Num(n) => Self {
                numeric: Some(n.to_rational()),
                text: n.to_string(),
            },
            other => Self {
                numeric: None,
                text: other.print_string(),
            },
        }
    }

    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (&self.numeric, &other.numeric) {
            (Some(a), Some(b)) => a.cmp(b),
            _ => self.text.cmp(&other.text),
        }
    }
}

fn optional_key(name: &str, args: &[Value]) -> Result<Option<Arc<crate::opcode::FunctionObject>>> {
    if !(1..=2).contains(&args.len()) {
        return Err(crate::error::RuntimeError::type_err(format!(
            "{name} requires (items, key?)"
        )));
    }
    if args.len() == 2 {
        Ok(Some(expect_function(name, args, 1)?))
    } else {
        Ok(None)
    }
}

fn coll_sorted(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let key = optional_key("sorted", args)?;
    let items = materialize_iter(vm, &args[0])?;
    let Some(key) = key else {
        let mut items = items;
        // 每元素只算一次显示串，避免比较器里反复分配。
        items.sort_by_cached_key(Value::print_string);
        return Ok(Value::List(Shared::new(items)));
    };
    // 先算好每个元素的键，避免比较器里反复调用用户函数或分配字符串。
    let mut keyed = Vec::with_capacity(items.len());
    for item in items {
        let k = vm.call_user_function(key.clone(), vec![item.clone()])?;
        keyed.push((SortKey::of(&k), item));
    }
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Value::List(Shared::new(
        keyed.into_iter().map(|(_, v)| v).collect(),
    )))
}

fn coll_reversed(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    super::expect_arity("reversed", args, 1)?;
    let mut items = materialize_iter(vm, &args[0])?;
    items.reverse();
    Ok(IteratorState::from_list(items).into_value())
}

fn coll_extreme(vm: &mut Vm, args: &[Value], name: &str, want_max: bool) -> Result<Value> {
    use std::cmp::Ordering;

    let key = optional_key(name, args)?;
    let items = materialize_iter(vm, &args[0])?;
    let empty = || crate::error::RuntimeError::msg(format!("{name} of empty"));
    let Some(key) = key else {
        // 无 key 时按显示串取极值；每个元素只分配一次字符串。
        let mut best: Option<(String, Value)> = None;
        for item in items {
            let k = item.print_string();
            let take = match &best {
                None => true,
                Some((bk, _)) => {
                    if want_max {
                        k > *bk
                    } else {
                        k < *bk
                    }
                }
            };
            if take {
                best = Some((k, item));
            }
        }
        return best.map(|(_, v)| v).ok_or_else(empty);
    };
    let mut best: Option<(SortKey, Value)> = None;
    for item in items {
        let k = vm.call_user_function(key.clone(), vec![item.clone()])?;
        let k = SortKey::of(&k);
        let take = match &best {
            None => true,
            Some((bk, _)) => {
                let ord = k.cmp(bk);
                (want_max && ord == Ordering::Greater) || (!want_max && ord == Ordering::Less)
            }
        };
        if take {
            best = Some((k, item));
        }
    }
    best.map(|(_, v)| v).ok_or_else(empty)
}

fn coll_min(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    coll_extreme(vm, args, "min", false)
}

fn coll_max(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    coll_extreme(vm, args, "max", true)
}

fn coll_sum(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("sum", args, 1)?;
    let items = materialize_iter(vm, &args[0])?;
    let mut total = BigInt::from(0);
    for item in items {
        if let Value::Num(n) = item {
            match n {
                Num::Small(x) => total += BigInt::from(x),
                Num::Int(x) => total += x.as_ref(),
                Num::Rat(r) if *r.denom() == BigInt::from(1) => total += r.numer(),
                Num::Rat(_) => {
                    return Err(crate::error::RuntimeError::type_err(
                        "sum requires integer values",
                    ));
                }
            }
        } else {
            return Err(crate::error::RuntimeError::type_err(
                "sum requires integer values",
            ));
        }
    }
    Ok(Value::Num(Num::from_bigint(total)))
}

fn coll_all(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("all", args, 1)?;
    let items = materialize_iter(vm, &args[0])?;
    Ok(Value::Bool(items.iter().all(Value::is_truthy)))
}

fn coll_any(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("any", args, 1)?;
    let items = materialize_iter(vm, &args[0])?;
    Ok(Value::Bool(items.iter().any(Value::is_truthy)))
}

fn coll_unique(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("unique", args, 1)?;
    let items = materialize_iter(vm, &args[0])?;
    let mut seen = crate::value::SetMap::new();
    let mut out = Vec::new();
    // 哈希键是快路径；一旦遇到不可哈希值（none、容器、enum 等），
    // 后续元素改用总相等逐项比较，避免混合列表去重被类型/哈希限制打断。
    let mut linear = false;
    for item in items {
        if !linear && let Ok(key) = ValueKey::from_value(&item) {
            if seen.insert(key) {
                out.push(item);
            }
            continue;
        }
        linear = true;
        let mut duplicate = false;
        for existing in &out {
            if vm.values_equal(existing, &item)? {
                duplicate = true;
                break;
            }
        }
        if !duplicate {
            out.push(item);
        }
    }
    Ok(Value::List(Shared::new(out)))
}

fn coll_first(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("first", args, 1)?;
    let items = materialize_iter(vm, &args[0])?;
    items
        .into_iter()
        .next()
        .ok_or_else(|| crate::error::RuntimeError::msg("first of empty"))
}

fn coll_last(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("last", args, 1)?;
    let items = materialize_iter(vm, &args[0])?;
    items
        .into_iter()
        .last()
        .ok_or_else(|| crate::error::RuntimeError::msg("last of empty"))
}

fn coll_nth(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    super::expect_arity("nth", args, 2)?;
    let n_i = expect_int("nth", args, 1)?;
    if n_i < 0 {
        return coll_index_err(vm, format!("nth index must be non-negative: {n_i}"));
    }
    let n = match usize::try_from(n_i) {
        Ok(n) => n,
        Err(_) => return coll_index_err(vm, format!("nth out of range: {n_i}")),
    };
    let items = materialize_iter(vm, &args[0])?;
    if let Some(v) = items.into_iter().nth(n) {
        return Ok(v);
    }
    coll_index_err(vm, format!("nth out of range: {n}"))
}

fn coll_index_err(vm: &mut Vm, msg: String) -> Result<Value> {
    let exc = crate::exceptions::make_exception(vm, "IndexError", msg)?;
    match vm.throw_value(exc) {
        Ok(()) => Ok(Value::None),
        Err(e) => Err(e),
    }
}

fn coll_flatten(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    super::expect_arity("flatten", args, 1)?;
    let mut out = Vec::new();
    for item in materialize_iter(vm, &args[0])? {
        match &item {
            Value::List(_) | Value::Tuple(_) | Value::Set(_) | Value::Iterator(_) => {
                out.extend(materialize_iter(vm, &item)?);
            }
            other => out.push(other.clone()),
        }
    }
    Ok(Value::List(Shared::new(out)))
}

fn coll_chunk(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    super::expect_arity("chunk", args, 2)?;
    let size = expect_int("chunk", args, 1)?;
    if size <= 0 {
        return Err(crate::error::RuntimeError::type_err(
            "chunk size must be positive",
        ));
    }
    let size = size as usize;
    let items = materialize_iter(vm, &args[0])?;
    let mut out = Vec::new();
    let mut cur = Vec::new();
    for item in items {
        cur.push(item);
        if cur.len() == size {
            out.push(Value::List(Shared::new(std::mem::take(&mut cur))));
        }
    }
    if !cur.is_empty() {
        out.push(Value::List(Shared::new(cur)));
    }
    Ok(Value::List(Shared::new(out)))
}

fn coll_count(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() == 1 {
        return Ok(Value::Num(Num::Small(
            materialize_iter(vm, &args[0])?.len() as i64,
        )));
    }
    if args.len() != 2 {
        return Err(crate::error::RuntimeError::type_err(
            "count requires 1 or 2 arguments",
        ));
    }
    let needle = &args[1];
    // 被查找值的显示串只算一次。
    let needle_text = needle.print_string();
    let mut n = 0i64;
    for item in materialize_iter(vm, &args[0])? {
        if item.print_string() == needle_text {
            n += 1;
        }
    }
    Ok(Value::Num(Num::Small(n)))
}

fn coll_group_by(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 2 {
        return Err(crate::error::RuntimeError::type_err(
            "group_by requires 2 arguments (xs, key_fn)",
        ));
    }
    let key_fn = expect_function("group_by", args, 1)?;
    let mut out = DictMap::new();
    for item in materialize_iter(vm, &args[0])? {
        let key_v = vm.call_user_function(key_fn.clone(), vec![item.clone()])?;
        let key = ValueKey::from_value(&key_v)?;
        if let Some(Value::List(list)) = out.get(&key).cloned() {
            list.borrow_mut().push(item);
        } else {
            out.insert(key, Value::List(Shared::new(vec![item])));
        }
    }
    Ok(Value::Dict(Shared::new(out)))
}
