//! Iterator state machine and value-to-iterator conversions.

use crate::error::RuntimeError;

use super::hash::value_key_to_value;
use super::*;

impl IteratorState {
    #[must_use]
    pub const fn from_range(start: i64, stop: i64, stride: i64) -> Self {
        Self {
            kind: IteratorKind::Range {
                current: start,
                stop,
                step: stride,
            },
        }
    }

    #[must_use]
    pub const fn from_list(items: Vec<Value>) -> Self {
        Self {
            kind: IteratorKind::List { items, index: 0 },
        }
    }

    #[must_use]
    pub const fn from_zip(children: Vec<Shared<Self>>) -> Self {
        Self {
            kind: IteratorKind::Zip { children },
        }
    }

    #[must_use]
    pub fn into_value(self) -> Value {
        Value::Iterator(Shared::new(self))
    }

    pub fn next_value(&mut self, vm: &mut crate::vm::Vm) -> crate::Result<Option<Value>> {
        match &mut self.kind {
            IteratorKind::Range {
                current,
                stop,
                step,
            } => {
                if (*step > 0 && *current >= *stop) || (*step < 0 && *current <= *stop) {
                    return Ok(None);
                }
                let val = Value::Num(Num::Small(*current));
                // Overflow steps beyond every representable exclusive stop.
                *current = current.checked_add(*step).unwrap_or(*stop);
                Ok(Some(val))
            }
            IteratorKind::List { items, index } => {
                if *index >= items.len() {
                    return Ok(None);
                }
                let val = items[*index].clone();
                *index += 1;
                Ok(Some(val))
            }
            IteratorKind::Zip { children } => {
                let mut out = Vec::new();
                for child in children.iter() {
                    let mut c = child.borrow_mut();
                    match c.next_value(vm)? {
                        Some(v) => out.push(v),
                        None => return Ok(None),
                    }
                }
                Ok(Some(Value::List(Shared::new(out))))
            }
            IteratorKind::Map { func, source } => {
                let mut src = source.borrow_mut();
                match src.next_value(vm)? {
                    Some(item) => {
                        let mapped = vm.call_user_function(func.clone(), vec![item])?;
                        Ok(Some(mapped))
                    }
                    None => Ok(None),
                }
            }
            IteratorKind::Filter { func, source } => loop {
                let mut src = source.borrow_mut();
                match src.next_value(vm)? {
                    Some(item) => {
                        let keep = vm.call_user_function(func.clone(), vec![item.clone()])?;
                        if keep.is_truthy() {
                            return Ok(Some(item));
                        }
                    }
                    None => return Ok(None),
                }
            },
            IteratorKind::GenExpr {
                source,
                arity,
                elem,
                guards,
            } => {
                let source = source.clone();
                let elem = elem.clone();
                let guards = guards.clone();
                let arity = *arity;
                loop {
                    let item = {
                        let mut src = source.borrow_mut();
                        src.next_value(vm)?
                    };
                    let Some(item) = item else {
                        return Ok(None);
                    };
                    let args = unpack_genexpr_args(item, arity)?;
                    let mut keep = true;
                    for g in &guards {
                        if !vm.call_user_function(g.clone(), args.clone())?.is_truthy() {
                            keep = false;
                            break;
                        }
                    }
                    if keep {
                        return Ok(Some(vm.call_user_function(elem, args)?));
                    }
                }
            }
            IteratorKind::Repeat { value, remaining } => match remaining {
                None => Ok(Some(value.clone())),
                Some(0) => Ok(None),
                Some(n) => {
                    *n -= 1;
                    Ok(Some(value.clone()))
                }
            },
            IteratorKind::Cycle { items, index } => {
                if items.is_empty() {
                    return Ok(None);
                }
                let i = *index;
                *index = (i + 1) % items.len();
                Ok(Some(items[i].clone()))
            }
            IteratorKind::Channel { channel } => {
                let ch = channel.clone();
                let v = vm.channel_recv(&ch)?;
                if matches!(v, Value::None) && ch.borrow().closed {
                    Ok(None)
                } else {
                    Ok(Some(v))
                }
            }
            IteratorKind::Take { remaining, source } => {
                if *remaining == 0 {
                    return Ok(None);
                }
                let source = source.clone();
                let next = source.borrow_mut().next_value(vm)?;
                match next {
                    Some(v) => {
                        *remaining -= 1;
                        Ok(Some(v))
                    }
                    None => Ok(None),
                }
            }
            IteratorKind::Skip { remaining, source } => {
                let source = source.clone();
                while *remaining > 0 {
                    let next = source.borrow_mut().next_value(vm)?;
                    match next {
                        Some(_) => *remaining -= 1,
                        None => return Ok(None),
                    }
                }
                let next = source.borrow_mut().next_value(vm)?;
                Ok(next)
            }
            IteratorKind::Enumerate { index, source } => {
                let source = source.clone();
                let next = source.borrow_mut().next_value(vm)?;
                match next {
                    Some(item) => {
                        let i = *index;
                        *index = index.saturating_add(1);
                        Ok(Some(Value::List(Shared::new(vec![
                            Value::Num(Num::Small(i as i64)),
                            item,
                        ]))))
                    }
                    None => Ok(None),
                }
            }
            IteratorKind::Chain { sources, current } => loop {
                if *current >= sources.len() {
                    return Ok(None);
                }
                let src = sources[*current].clone();
                let next = src.borrow_mut().next_value(vm)?;
                match next {
                    Some(v) => return Ok(Some(v)),
                    None => *current += 1,
                }
            },
            IteratorKind::Accumulate {
                func,
                source,
                initial,
                acc,
            } => {
                if let Some(init) = initial.take() {
                    *acc = Some(init.clone());
                    return Ok(Some(init));
                }
                let source = source.clone();
                let func = func.clone();
                let next = source.borrow_mut().next_value(vm)?;
                match next {
                    Some(item) => match acc.clone() {
                        Some(prev) => {
                            let next_acc = match &func {
                                Some(f) => vm.call_user_function(f.clone(), vec![prev, item])?,
                                None => vm.add_values(&prev, &item)?,
                            };
                            *acc = Some(next_acc.clone());
                            Ok(Some(next_acc))
                        }
                        None => {
                            *acc = Some(item.clone());
                            Ok(Some(item))
                        }
                    },
                    None => Ok(None),
                }
            }
            IteratorKind::Pairwise { source, prev } => {
                let source = source.clone();
                loop {
                    let Some(item) = source.borrow_mut().next_value(vm)? else {
                        return Ok(None);
                    };
                    if let Some(p) = prev.take() {
                        *prev = Some(item.clone());
                        return Ok(Some(Value::List(Shared::new(vec![p, item]))));
                    }
                    *prev = Some(item);
                }
            }
            IteratorKind::ZipLongest {
                children,
                fill,
                done,
            } => {
                let children = children.clone();
                let fill = fill.clone();
                let mut out = Vec::with_capacity(children.len());
                let mut any = false;
                for (i, child) in children.iter().enumerate() {
                    if done[i] {
                        out.push(fill.clone());
                        continue;
                    }
                    match child.borrow_mut().next_value(vm)? {
                        Some(v) => {
                            any = true;
                            out.push(v);
                        }
                        None => {
                            done[i] = true;
                            out.push(fill.clone());
                        }
                    }
                }
                if !any {
                    return Ok(None);
                }
                Ok(Some(Value::List(Shared::new(out))))
            }
            IteratorKind::FlatMap {
                func,
                source,
                inner,
            } => {
                let source = source.clone();
                let func = func.clone();
                loop {
                    if let Some(inner_it) = inner.clone() {
                        match inner_it.borrow_mut().next_value(vm)? {
                            Some(v) => return Ok(Some(v)),
                            None => *inner = None,
                        }
                    }
                    let Some(item) = source.borrow_mut().next_value(vm)? else {
                        return Ok(None);
                    };
                    let mapped = vm.call_user_function(func.clone(), vec![item])?;
                    let mapped_it = vm.to_iterator_shared(&mapped)?;
                    *inner = Some(mapped_it);
                }
            }
            IteratorKind::User { obj } => {
                let obj = obj.clone();
                match vm.try_call_magic(&obj, "__next__", vec![]) {
                    Some(Ok(v)) => Ok(Some(v)),
                    Some(Err(e)) if e.kind() == crate::error::ExceptionKind::StopIteration => {
                        vm.active_exception = None;
                        Ok(None)
                    }
                    Some(Err(e)) => Err(e),
                    None => Err(RuntimeError::type_err(
                        "iterator protocol requires __next__",
                    )),
                }
            }
            IteratorKind::Generator { .. } => Err(RuntimeError::msg(
                "internal: generator iteration must use Vm::advance_iterator",
            )),
        }
    }
}

/// 与 `value_to_iterable` 类似，但 Stream 拉取体与 Iterator 共享同一状态（不克隆游标）。
pub fn value_to_iterator_shared(v: &Value) -> crate::Result<Shared<IteratorState>> {
    match v {
        Value::Iterator(it) => Ok(it.clone()),
        Value::Stream(s) => match &*s.borrow() {
            StreamInner::Channel(ch) => Ok(Shared::new(IteratorState {
                kind: IteratorKind::Channel {
                    channel: ch.clone(),
                },
            })),
            StreamInner::Iter(it) => Ok(it.clone()),
        },
        other => Ok(Shared::new(value_to_iterable(other)?)),
    }
}

fn unpack_genexpr_args(item: Value, arity: usize) -> crate::Result<Vec<Value>> {
    if arity <= 1 {
        return Ok(vec![item]);
    }
    match item {
        Value::List(l) => {
            let items = l.borrow().clone();
            if items.len() != arity {
                return Err(crate::error::RuntimeError::msg(format!(
                    "generator expression expected {arity} values, got {}",
                    items.len()
                )));
            }
            Ok(items)
        }
        Value::Tuple(t) => {
            if t.len() != arity {
                return Err(crate::error::RuntimeError::msg(format!(
                    "generator expression expected {arity} values, got {}",
                    t.len()
                )));
            }
            Ok(t.to_vec())
        }
        _ => Err(crate::error::RuntimeError::type_err(
            "generator expression multi-binding requires list/tuple item",
        )),
    }
}

pub fn value_to_iterable(v: &Value) -> crate::Result<IteratorState> {
    match v {
        Value::Iterator(it) => Ok(it.borrow().clone()),
        Value::List(list) => Ok(IteratorState::from_list(list.borrow().clone())),
        Value::Tuple(t) => Ok(IteratorState::from_list(t.to_vec())),
        Value::Frozen(frozen) => match frozen.as_ref() {
            FrozenValue::List(items) => Ok(IteratorState::from_list(items.to_vec())),
            FrozenValue::Set(items) => Ok(IteratorState::from_list(
                items.iter().map(value_key_to_value).collect(),
            )),
            FrozenValue::Dict(items) => Ok(IteratorState::from_list(
                items
                    .iter()
                    .map(|(key, value)| {
                        Value::Frozen(Arc::new(FrozenValue::List(
                            vec![value_key_to_value(key), value.clone()].into(),
                        )))
                    })
                    .collect(),
            )),
        },
        Value::Set(s) => {
            let items: Vec<Value> = s.borrow().iter().map(value_key_to_value).collect();
            Ok(IteratorState::from_list(items))
        }
        Value::Bytes(b) => Ok(IteratorState::from_list(
            b.iter()
                .map(|&byte| Value::Num(Num::Small(i64::from(byte))))
                .collect(),
        )),
        Value::Text(s) => Ok(IteratorState::from_list(
            s.chars().map(|c| Value::Text(c.to_string())).collect(),
        )),
        Value::Channel(ch) => Ok(IteratorState {
            kind: IteratorKind::Channel {
                channel: ch.clone(),
            },
        }),
        Value::Stream(s) => match &*s.borrow() {
            StreamInner::Channel(ch) => Ok(IteratorState {
                kind: IteratorKind::Channel {
                    channel: ch.clone(),
                },
            }),
            // 拉取游标不可克隆：调用方应走 `value_to_iterator_shared`。
            StreamInner::Iter(it) => Ok(it.borrow().clone()),
        },
        Value::Dict(d) => {
            let items: Vec<Value> = d
                .borrow()
                .iter()
                .map(|(k, v)| Value::List(Shared::new(vec![value_key_to_value(k), v.clone()])))
                .collect();
            Ok(IteratorState::from_list(items))
        }
        Value::Deque(d) => {
            let items: Vec<Value> = d.borrow().items.iter().cloned().collect();
            Ok(IteratorState::from_list(items))
        }
        Value::Heap(h) => Ok(IteratorState::from_list(h.borrow().sorted_values())),
        _ => Err(crate::error::RuntimeError::type_err(
            "object is not iterable",
        )),
    }
}
