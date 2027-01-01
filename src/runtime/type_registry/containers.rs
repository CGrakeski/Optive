//! `deque` / `heap` 的构造、方法表与迭代/转换辅助。
//!
//! 两者都是独立的一等容器类型（独立 `Value` 变体），不与 `list` 共享方法或相等；
//! 互转统一走 `T.(x)` 转换表。

use crate::Result;
use crate::error::RuntimeError;
use crate::shared::Shared;
use crate::value::{DictMap, HeapEntry, HeapPriority, Num, Value, ValueKey};
use crate::vm::Vm;

fn arg_count_err(name: &str, msg: &str) -> RuntimeError {
    RuntimeError::type_err(format!("{name} {msg}"))
}

fn expect_one_arg<'a>(name: &str, args: &'a [Value]) -> Result<&'a Value> {
    if args.len() != 1 {
        return Err(arg_count_err(name, "requires 1 argument"));
    }
    Ok(&args[0])
}

fn num_to_isize(n: &Num, what: &str) -> Result<isize> {
    match n {
        Num::Small(i) => Ok(*i as isize),
        Num::Int(bi) => bi
            .as_ref()
            .try_into()
            .map_err(|_| RuntimeError::index_err(format!("{what} out of range"))),
        Num::Rat(r) => {
            if r.denom() == &num_bigint::BigInt::from(1) {
                let i: i64 = r
                    .numer()
                    .try_into()
                    .map_err(|_| RuntimeError::type_err(format!("{what} must be integer")))?;
                Ok(i as isize)
            } else {
                Err(RuntimeError::type_err(format!("{what} must be integer")))
            }
        }
    }
}

fn value_to_isize(value: &Value, what: &str) -> Result<isize> {
    match value {
        Value::Num(n) => num_to_isize(n, what),
        _ => Err(RuntimeError::type_err(format!("{what} must be integer"))),
    }
}

fn parse_maxlen(value: &Value) -> Result<Option<usize>> {
    match value {
        Value::None => Ok(None),
        Value::Num(n) => {
            let i = num_to_isize(n, "maxlen")?;
            if i < 0 {
                return Err(RuntimeError::value_err("maxlen must be non-negative"));
            }
            Ok(Some(i as usize))
        }
        other => Err(RuntimeError::type_err(format!(
            "maxlen must be an integer or none, got {}",
            other.type_name()
        ))),
    }
}

fn take_keyword(kwargs: &mut DictMap, name: &str) -> Option<Value> {
    kwargs.remove(&ValueKey::Text(name.to_string()))
}

fn reject_extra_keywords(func: &str, kwargs: &DictMap) -> Result<()> {
    if let Some((key, _)) = kwargs.iter().next() {
        let name = match key {
            ValueKey::Text(s) => s.clone(),
            _ => String::from("?"),
        };
        return Err(RuntimeError::type_err(format!(
            "{func}() got an unexpected keyword argument '{name}'"
        )));
    }
    Ok(())
}

fn duplicate_keyword(func: &str, name: &str) -> RuntimeError {
    RuntimeError::type_err(format!(
        "{func}() got multiple values for argument '{name}'"
    ))
}

fn deque_push_back(inner: &mut crate::value::DequeInner, value: Value) {
    match inner.maxlen {
        Some(0) => {}
        Some(max) => {
            if inner.items.len() >= max {
                inner.items.pop_front();
            }
            inner.items.push_back(value);
        }
        None => inner.items.push_back(value),
    }
}

fn deque_push_front(inner: &mut crate::value::DequeInner, value: Value) {
    match inner.maxlen {
        Some(0) => {}
        Some(max) => {
            if inner.items.len() >= max {
                inner.items.pop_back();
            }
            inner.items.push_front(value);
        }
        None => inner.items.push_front(value),
    }
}

/// `deque(...)` / `deque.(xs)` 构造。
pub(super) fn construct_deque_value(vm: &mut Vm, args: Vec<Value>, kwargs: DictMap) -> Result<Value> {
    let mut kwargs = kwargs;
    if args.len() > 2 {
        return Err(arg_count_err(
            "deque",
            "expects at most 2 positional arguments (iterable, maxlen)",
        ));
    }
    let mut iterable = args.first().cloned();
    let mut maxlen = match args.get(1) {
        Some(v) => parse_maxlen(v)?,
        None => None,
    };
    if let Some(v) = take_keyword(&mut kwargs, "maxlen") {
        if args.len() > 1 {
            return Err(duplicate_keyword("deque", "maxlen"));
        }
        maxlen = parse_maxlen(&v)?;
    }
    reject_extra_keywords("deque", &kwargs)?;
    if let Some(iter) = iterable.take() {
        let it = vm.to_iterator_shared(&iter)?;
        let mut inner = crate::value::DequeInner {
            items: std::collections::VecDeque::new(),
            maxlen,
        };
        while let Some(item) = vm.advance_iterator(&it)? {
            deque_push_back(&mut inner, item);
        }
        let value = Value::Deque(Shared::new(inner));
        vm.track_value(&value);
        Ok(value)
    } else {
        let value = Value::Deque(Shared::new(crate::value::DequeInner {
            items: std::collections::VecDeque::new(),
            maxlen,
        }));
        vm.track_value(&value);
        Ok(value)
    }
}

fn call_key_fn(vm: &mut Vm, key: &Value, value: Value) -> Result<HeapPriority> {
    let computed = match key {
        Value::Function(func) => vm.call_user_function(func.clone(), vec![value])?,
        Value::Builtin(builtin) => (builtin.func)(vm, &[value])?,
        other => {
            return Err(RuntimeError::type_err(format!(
                "heap key must be callable or none, got {}",
                other.type_name()
            )));
        }
    };
    Ok(HeapPriority::of(&computed))
}

fn validate_key(value: &Value) -> Result<Option<Value>> {
    match value {
        Value::None => Ok(None),
        Value::Function(_) | Value::Builtin(_) => Ok(Some(value.clone())),
        other => Err(RuntimeError::type_err(format!(
            "heap key must be callable or none, got {}",
            other.type_name()
        ))),
    }
}

/// `heap(...)` 构造：默认最小堆，可带 `key` / `reverse`。
pub(super) fn construct_heap_value(vm: &mut Vm, args: Vec<Value>, kwargs: DictMap) -> Result<Value> {
    let mut kwargs = kwargs;
    if args.len() > 3 {
        return Err(arg_count_err(
            "heap",
            "expects at most 3 positional arguments (iterable, key, reverse)",
        ));
    }
    let iterable = args.first().cloned();
    let mut key_val = args.get(1).cloned().unwrap_or(Value::None);
    let mut reverse_val = args.get(2).cloned().unwrap_or(Value::Bool(false));
    if let Some(v) = take_keyword(&mut kwargs, "key") {
        if args.len() > 1 {
            return Err(duplicate_keyword("heap", "key"));
        }
        key_val = v;
    }
    if let Some(v) = take_keyword(&mut kwargs, "reverse") {
        if args.len() > 2 {
            return Err(duplicate_keyword("heap", "reverse"));
        }
        reverse_val = v;
    }
    reject_extra_keywords("heap", &kwargs)?;
    let reverse = match reverse_val {
        Value::Bool(b) => b,
        other => {
            return Err(RuntimeError::type_err(format!(
                "heap reverse must be bool, got {}",
                other.type_name()
            )));
        }
    };
    let key = validate_key(&key_val)?;
    build_heap_from_iterable(vm, iterable.as_ref(), key, reverse)
}

pub(super) fn build_heap_from_iterable(
    vm: &mut Vm,
    iterable: Option<&Value>,
    key: Option<Value>,
    reverse: bool,
) -> Result<Value> {
    let mut entries: Vec<HeapEntry> = Vec::new();
    let mut next_seq = 0u64;
    if let Some(iter) = iterable {
        let it = vm.to_iterator_shared(iter)?;
        while let Some(item) = vm.advance_iterator(&it)? {
            let priority = match &key {
                Some(k) => call_key_fn(vm, k, item.clone())?,
                None => HeapPriority::of(&item),
            };
            heap_push_entry(
                &mut entries,
                HeapEntry {
                    priority,
                    seq: next_seq,
                    value: item,
                },
                reverse,
            );
            next_seq += 1;
        }
    }
    let value = Value::Heap(Shared::new(crate::value::HeapInner {
        entries,
        key,
        reverse,
        next_seq,
    }));
    vm.track_value(&value);
    Ok(value)
}

fn heap_before(a: &HeapEntry, b: &HeapEntry, reverse: bool) -> bool {
    let ord = a.priority.cmp_priority(&b.priority);
    let ord = if reverse { ord.reverse() } else { ord };
    match ord {
        std::cmp::Ordering::Less => true,
        std::cmp::Ordering::Greater => false,
        std::cmp::Ordering::Equal => a.seq < b.seq,
    }
}

fn sift_down(entries: &mut [HeapEntry], mut i: usize, reverse: bool) {
    let len = entries.len();
    loop {
        let left = 2 * i + 1;
        let right = left + 1;
        let mut best = i;
        if left < len && heap_before(&entries[left], &entries[best], reverse) {
            best = left;
        }
        if right < len && heap_before(&entries[right], &entries[best], reverse) {
            best = right;
        }
        if best == i {
            break;
        }
        entries.swap(i, best);
        i = best;
    }
}

pub(super) fn heap_push_entry(entries: &mut Vec<HeapEntry>, entry: HeapEntry, reverse: bool) {
    entries.push(entry);
    let mut i = entries.len() - 1;
    while i > 0 {
        let parent = (i - 1) / 2;
        if heap_before(&entries[i], &entries[parent], reverse) {
            entries.swap(i, parent);
            i = parent;
        } else {
            break;
        }
    }
}

fn heap_pop_entry(entries: &mut Vec<HeapEntry>, reverse: bool) -> Option<HeapEntry> {
    let last = entries.pop()?;
    if entries.is_empty() {
        return Some(last);
    }
    let top = std::mem::replace(&mut entries[0], last);
    sift_down(entries, 0, reverse);
    Some(top)
}

fn heapify(entries: &mut [HeapEntry], reverse: bool) {
    if entries.len() < 2 {
        return;
    }
    for start in (0..entries.len() / 2).rev() {
        sift_down(entries, start, reverse);
    }
}

// ---------------------------------------------------------------------------
// deque 方法表
// ---------------------------------------------------------------------------

pub fn get_deque_method(
    deque: &Shared<crate::value::DequeInner>,
    field: &str,
) -> Result<Value> {
    match field {
        "maxlen" => match deque.borrow().maxlen {
            Some(n) => Ok(Value::Num(Num::Small(n as i64))),
            None => Ok(Value::None),
        },
        "append" => {
            let d = deque.clone();
            Ok(Value::builtin(field, move |_vm, args| {
                let v = expect_one_arg("append", args)?;
                deque_push_back(&mut d.borrow_mut(), v.clone());
                Ok(Value::None)
            }))
        }
        "appendleft" => {
            let d = deque.clone();
            Ok(Value::builtin(field, move |_vm, args| {
                let v = expect_one_arg("appendleft", args)?;
                deque_push_front(&mut d.borrow_mut(), v.clone());
                Ok(Value::None)
            }))
        }
        "pop" => {
            let d = deque.clone();
            Ok(Value::builtin(field, move |_vm, args| {
                if !args.is_empty() {
                    return Err(arg_count_err("pop", "takes no arguments"));
                }
                d.borrow_mut()
                    .items
                    .pop_back()
                    .ok_or_else(|| RuntimeError::index_err("pop from empty deque"))
            }))
        }
        "popleft" => {
            let d = deque.clone();
            Ok(Value::builtin(field, move |_vm, args| {
                if !args.is_empty() {
                    return Err(arg_count_err("popleft", "takes no arguments"));
                }
                d.borrow_mut()
                    .items
                    .pop_front()
                    .ok_or_else(|| RuntimeError::index_err("popleft from empty deque"))
            }))
        }
        "extend" => {
            let d = deque.clone();
            Ok(Value::builtin(field, move |vm, args| {
                let iterable = expect_one_arg("extend", args)?;
                let it = vm.to_iterator_shared(iterable)?;
                while let Some(item) = vm.advance_iterator(&it)? {
                    deque_push_back(&mut d.borrow_mut(), item);
                }
                Ok(Value::None)
            }))
        }
        "extendleft" => {
            let d = deque.clone();
            Ok(Value::builtin(field, move |vm, args| {
                let iterable = expect_one_arg("extendleft", args)?;
                let it = vm.to_iterator_shared(iterable)?;
                while let Some(item) = vm.advance_iterator(&it)? {
                    deque_push_front(&mut d.borrow_mut(), item);
                }
                Ok(Value::None)
            }))
        }
        "rotate" => {
            let d = deque.clone();
            Ok(Value::builtin(field, move |_vm, args| {
                if args.len() > 1 {
                    return Err(arg_count_err("rotate", "takes at most 1 argument"));
                }
                let n = match args.first() {
                    Some(v) => value_to_isize(v, "rotate count")?,
                    None => 1,
                };
                let mut inner = d.borrow_mut();
                let len = inner.items.len() as isize;
                if len > 1 {
                    let shift = n.rem_euclid(len) as usize;
                    if shift != 0 {
                        inner.items.rotate_right(shift);
                    }
                }
                Ok(Value::None)
            }))
        }
        "insert" => {
            let d = deque.clone();
            Ok(Value::builtin(field, move |_vm, args| {
                if args.len() != 2 {
                    return Err(arg_count_err("insert", "requires 2 arguments (index, value)"));
                }
                let i = value_to_isize(&args[0], "insert index")?;
                let mut inner = d.borrow_mut();
                let len = inner.items.len();
                if let Some(max) = inner.maxlen
                    && len >= max
                {
                    return Err(RuntimeError::index_err(
                        "deque already at its maximum size",
                    ));
                }
                let idx = if i < 0 {
                    (len as isize + i).max(0) as usize
                } else {
                    (i as usize).min(len)
                };
                inner.items.insert(idx, args[1].clone());
                Ok(Value::None)
            }))
        }
        "remove" => {
            let d = deque.clone();
            Ok(Value::builtin(field, move |vm, args| {
                let needle = expect_one_arg("remove", args)?;
                let snapshot: Vec<Value> = d.borrow().items.iter().cloned().collect();
                let mut found = None;
                for (idx, item) in snapshot.iter().enumerate() {
                    if vm.values_equal(item, needle)? {
                        found = Some(idx);
                        break;
                    }
                }
                let Some(idx) = found else {
                    return Err(RuntimeError::value_err(
                        "deque.remove(x): x not in deque",
                    ));
                };
                d.borrow_mut().items.remove(idx);
                Ok(Value::None)
            }))
        }
        "index" => {
            let d = deque.clone();
            Ok(Value::builtin(field, move |vm, args| {
                let needle = expect_one_arg("index", args)?;
                let snapshot: Vec<Value> = d.borrow().items.iter().cloned().collect();
                for (idx, item) in snapshot.iter().enumerate() {
                    if vm.values_equal(item, needle)? {
                        return Ok(Value::Num(Num::Small(idx as i64)));
                    }
                }
                Err(RuntimeError::value_err("deque.index(x): x not in deque"))
            }))
        }
        "count" => {
            let d = deque.clone();
            Ok(Value::builtin(field, move |vm, args| {
                let needle = expect_one_arg("count", args)?;
                let snapshot: Vec<Value> = d.borrow().items.iter().cloned().collect();
                let mut n = 0i64;
                for item in snapshot.iter() {
                    if vm.values_equal(item, needle)? {
                        n += 1;
                    }
                }
                Ok(Value::Num(Num::Small(n)))
            }))
        }
        "reverse" => {
            let d = deque.clone();
            Ok(Value::builtin(field, move |_vm, _args| {
                d.borrow_mut().items.make_contiguous().reverse();
                Ok(Value::None)
            }))
        }
        "copy" => {
            let d = deque.clone();
            Ok(Value::builtin(field, move |vm, _args| {
                let value = Value::Deque(Shared::new(d.borrow().clone()));
                vm.track_value(&value);
                Ok(value)
            }))
        }
        _ => Err(RuntimeError::attr_err(format!(
            "deque has no method {field}"
        ))),
    }
}

// ---------------------------------------------------------------------------
// heap 方法表
// ---------------------------------------------------------------------------

pub fn get_heap_method(heap: &Shared<crate::value::HeapInner>, field: &str) -> Result<Value> {
    match field {
        "push" => {
            let h = heap.clone();
            Ok(Value::builtin(field, move |vm, args| {
                let item = expect_one_arg("push", args)?.clone();
                let key = h.borrow().key.clone();
                let priority = match &key {
                    Some(k) => call_key_fn(vm, k, item.clone())?,
                    None => HeapPriority::of(&item),
                };
                let mut inner = h.borrow_mut();
                let seq = inner.next_seq;
                inner.next_seq += 1;
                let reverse = inner.reverse;
                heap_push_entry(
                    &mut inner.entries,
                    HeapEntry {
                        priority,
                        seq,
                        value: item,
                    },
                    reverse,
                );
                Ok(Value::None)
            }))
        }
        "pop" => {
            let h = heap.clone();
            Ok(Value::builtin(field, move |_vm, args| {
                if !args.is_empty() {
                    return Err(arg_count_err("pop", "takes no arguments"));
                }
                let mut inner = h.borrow_mut();
                let reverse = inner.reverse;
                heap_pop_entry(&mut inner.entries, reverse)
                    .map(|e| e.value)
                    .ok_or_else(|| RuntimeError::index_err("pop from empty heap"))
            }))
        }
        "peek" => {
            let h = heap.clone();
            Ok(Value::builtin(field, move |_vm, args| {
                if !args.is_empty() {
                    return Err(arg_count_err("peek", "takes no arguments"));
                }
                h.borrow()
                    .entries
                    .first()
                    .map(|e| e.value.clone())
                    .ok_or_else(|| RuntimeError::index_err("peek from empty heap"))
            }))
        }
        "reheap" => {
            let h = heap.clone();
            Ok(Value::builtin(field, move |vm, args| {
                if !args.is_empty() {
                    return Err(arg_count_err("reheap", "takes no arguments"));
                }
                let (key, reverse, mut entries) = {
                    let inner = h.borrow();
                    (inner.key.clone(), inner.reverse, inner.entries.clone())
                };
                if let Some(k) = &key {
                    for entry in &mut entries {
                        entry.priority = call_key_fn(vm, k, entry.value.clone())?;
                    }
                }
                heapify(&mut entries, reverse);
                h.borrow_mut().entries = entries;
                Ok(Value::None)
            }))
        }
        "copy" => {
            let h = heap.clone();
            Ok(Value::builtin(field, move |vm, _args| {
                let value = Value::Heap(Shared::new(h.borrow().clone()));
                vm.track_value(&value);
                Ok(value)
            }))
        }
        _ => Err(RuntimeError::attr_err(format!(
            "heap has no method {field}"
        ))),
    }
}

/// `deque` / `heap` 表构造入口（供 coercion 的 `__convert__` 调用）。
pub(super) fn new_deque_from_iterable(vm: &mut Vm, value: &Value) -> Result<Value> {
    construct_deque_value(vm, vec![value.clone()], DictMap::new())
}

pub(super) fn new_heap_from_iterable(vm: &mut Vm, value: &Value) -> Result<Value> {
    build_heap_from_iterable(vm, Some(value), None, false)
}

/// 供 `list.(x)` 使用的 deque/heap 物化。
pub(super) fn deque_to_vec(deque: &Shared<crate::value::DequeInner>) -> Vec<Value> {
    deque.borrow().items.iter().cloned().collect()
}
