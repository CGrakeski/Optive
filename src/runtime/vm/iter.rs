//! 迭代器推进、生成器恢复和 zip 迭代。

use super::support::*;
use super::validate::validate_function_hot;
use super::*;

impl Vm {
    pub(crate) fn advance_iterator(
        &mut self,
        state: &Shared<IteratorState>,
    ) -> Result<Option<Value>> {
        if matches!(&state.borrow().kind, IteratorKind::Generator { .. }) {
            return self.resume_generator(state);
        }
        loop {
            let mut borrowed = state.borrow_mut();
            match &mut borrowed.kind {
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
                    return Ok(Some(val));
                }
                IteratorKind::List { items, index } => {
                    if *index >= items.len() {
                        return Ok(None);
                    }
                    let val = items[*index].clone();
                    *index += 1;
                    return Ok(Some(val));
                }
                IteratorKind::Zip { children } => {
                    let mut out = Vec::new();
                    for child in children.iter() {
                        match self.advance_iterator(child)? {
                            Some(v) => out.push(v),
                            None => return Ok(None),
                        }
                    }
                    return Ok(Some(Value::List(Shared::new(out))));
                }
                IteratorKind::Map { func, source } => {
                    let func = func.clone();
                    let source = source.clone();
                    match self.advance_iterator(&source)? {
                        Some(item) => return self.call_user_function(func, vec![item]).map(Some),
                        None => return Ok(None),
                    }
                }
                IteratorKind::Filter { func, source } => {
                    let func = func.clone();
                    let source = source.clone();
                    match self.advance_iterator(&source)? {
                        Some(item) => {
                            if self
                                .call_user_function(func, vec![item.clone()])?
                                .is_truthy()
                            {
                                return Ok(Some(item));
                            }
                        }
                        None => return Ok(None),
                    }
                }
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
                    match self.advance_iterator(&source)? {
                        Some(item) => {
                            let args = unpack_genexpr_args_vm(item, arity)?;
                            let mut keep = true;
                            for g in &guards {
                                if !self
                                    .call_user_function(g.clone(), args.clone())?
                                    .is_truthy()
                                {
                                    keep = false;
                                    break;
                                }
                            }
                            if keep {
                                return Ok(Some(self.call_user_function(elem, args)?));
                            }
                        }
                        None => return Ok(None),
                    }
                }
                IteratorKind::Repeat { value, remaining } => {
                    let value = value.clone();
                    match remaining {
                        None => return Ok(Some(value)),
                        Some(0) => return Ok(None),
                        Some(n) => {
                            *n -= 1;
                            return Ok(Some(value));
                        }
                    }
                }
                IteratorKind::Cycle { items, index } => {
                    if items.is_empty() {
                        return Ok(None);
                    }
                    let i = *index;
                    *index = (i + 1) % items.len();
                    return Ok(Some(items[i].clone()));
                }
                IteratorKind::Channel { channel } => {
                    let ch = channel.clone();
                    let v = self.channel_recv(&ch)?;
                    // 关闭后 recv 返回 none → 迭代结束（与 docs 一致；无法与合法 none 载荷区分）。
                    if matches!(v, Value::None) && ch.borrow().closed {
                        return Ok(None);
                    }
                    return Ok(Some(v));
                }
                IteratorKind::Take { remaining, source } => {
                    if *remaining == 0 {
                        return Ok(None);
                    }
                    let source = source.clone();
                    match self.advance_iterator(&source)? {
                        Some(v) => {
                            *remaining -= 1;
                            return Ok(Some(v));
                        }
                        None => return Ok(None),
                    }
                }
                IteratorKind::Skip { remaining, source } => {
                    let source = source.clone();
                    while *remaining > 0 {
                        match self.advance_iterator(&source)? {
                            Some(_) => *remaining -= 1,
                            None => return Ok(None),
                        }
                    }
                    return self.advance_iterator(&source);
                }
                IteratorKind::Enumerate { index, source } => {
                    let source = source.clone();
                    match self.advance_iterator(&source)? {
                        Some(item) => {
                            let i = *index;
                            *index = index.saturating_add(1);
                            return Ok(Some(Value::List(Shared::new(vec![
                                Value::Num(Num::Small(i as i64)),
                                item,
                            ]))));
                        }
                        None => return Ok(None),
                    }
                }
                IteratorKind::Chain { sources, current } => {
                    while *current < sources.len() {
                        let src = sources[*current].clone();
                        match self.advance_iterator(&src)? {
                            Some(v) => return Ok(Some(v)),
                            None => *current += 1,
                        }
                    }
                    return Ok(None);
                }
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
                    match self.advance_iterator(&source)? {
                        Some(item) => match acc.clone() {
                            Some(prev) => {
                                let next_acc = match &func {
                                    Some(f) => {
                                        self.call_user_function(f.clone(), vec![prev, item])?
                                    }
                                    None => self.add_values(&prev, &item)?,
                                };
                                *acc = Some(next_acc.clone());
                                return Ok(Some(next_acc));
                            }
                            None => {
                                *acc = Some(item.clone());
                                return Ok(Some(item));
                            }
                        },
                        None => return Ok(None),
                    }
                }
                IteratorKind::Pairwise { source, prev } => {
                    let source = source.clone();
                    loop {
                        let Some(item) = self.advance_iterator(&source)? else {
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
                        match self.advance_iterator(child)? {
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
                    return Ok(Some(Value::List(Shared::new(out))));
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
                            match self.advance_iterator(&inner_it)? {
                                Some(v) => return Ok(Some(v)),
                                None => *inner = None,
                            }
                        }
                        let Some(item) = self.advance_iterator(&source)? else {
                            return Ok(None);
                        };
                        let mapped = self.call_user_function(func.clone(), vec![item])?;
                        let mapped_it = self.to_iterator_shared(&mapped)?;
                        *inner = Some(mapped_it);
                    }
                }
                IteratorKind::User { obj } => {
                    let obj = obj.clone();
                    drop(borrowed);
                    #[cfg(feature = "python")]
                    if let Value::Python(object) = &obj {
                        crate::runtime::python::check_access(self)?;
                        return match object.invoke(optive_python_abi::NEXT, &[]) {
                            Ok(value) => Ok(Some(value)),
                            Err(error) if error.kind() == crate::ExceptionKind::StopIteration => {
                                Ok(None)
                            }
                            Err(error) => Err(error),
                        };
                    }
                    match self.try_call_magic(&obj, "__next__", vec![]) {
                        Some(Ok(v)) => return Ok(Some(v)),
                        Some(Err(e)) if e.kind() == crate::error::ExceptionKind::StopIteration => {
                            self.active_exception = None;
                            return Ok(None);
                        }
                        Some(Err(e)) => return Err(e),
                        None => {
                            return Err(RuntimeError::type_err(
                                "iterator protocol requires __next__",
                            ));
                        }
                    }
                }
                IteratorKind::Generator { .. } => {
                    unreachable!("generators handled before advance_iterator loop");
                }
            }
        }
    }

    pub(super) fn make_generator_iterator(
        &mut self,
        func: Arc<FunctionObject>,
        args: Vec<Value>,
    ) -> Result<Value> {
        let func = self.ensure_func_types_resolved(func)?;
        let args = self.apply_implicit_param_converts(&func, args)?;
        if self.active_exception.is_some() {
            return Ok(Value::None);
        }
        self.check_strong_params(&func, &args)?;
        if self.active_exception.is_some() {
            return Ok(Value::None);
        }

        let captured_len = func
            .captured
            .as_ref()
            .map_or(0, std::collections::HashMap::len);
        let frame_size = func.frame_slots.max(func.params.len() + captured_len);
        let mut locals = vec![Value::None; frame_size];
        let mut name_map = if func.uses_name_map() {
            Some(FxHashMap::default())
        } else {
            None
        };

        let mut slot = func.params.len();
        if let Some(captured) = &func.captured {
            let mut caps: Vec<_> = captured.iter().collect();
            caps.sort_by(|a, b| a.0.cmp(b.0));
            for (name, val) in caps {
                if func.params.iter().any(|p| p.name == *name) {
                    continue;
                }
                if slot < locals.len() {
                    locals[slot] = val.clone();
                }
                if let Some(names) = name_map.as_mut() {
                    names.insert(name.clone(), slot);
                }
                slot += 1;
            }
        }
        for (i, val) in args.into_iter().enumerate() {
            if i < locals.len() {
                locals[i] = val;
            }
            if let (Some(names), Some(param)) = (name_map.as_mut(), func.params.get(i)) {
                names.insert(param.name.clone(), i);
            }
        }
        if let Some(names) = name_map.as_mut() {
            for (i, param) in func.params.iter().enumerate() {
                names.entry(param.name.clone()).or_insert(i);
            }
        }

        Ok(IteratorState {
            kind: IteratorKind::Generator {
                func,
                locals,
                name_map,
                local_consts: LocalConstState::default(),
                pc: 0,
                exhausted: false,
                yield_from: None,
                paused_try: Vec::new(),
                paused_iters: Vec::new(),
                paused_fast_ret: Vec::new(),
            },
        }
        .into_value())
    }

    pub(super) fn resume_generator(
        &mut self,
        state: &Shared<IteratorState>,
    ) -> Result<Option<Value>> {
        // 生成器可以嵌套恢复（外层生成器用 for/next/yield from 消费内层）。
        // 保存并恢复当前恢复上下文，避免内层返回后外层后续 yield 失去归属。
        let saved_active = self.active_generator.clone();
        let saved_resuming = self.generator_resuming;
        let result = self.resume_generator_inner(state);
        self.active_generator = saved_active;
        self.generator_resuming = saved_resuming;
        result
    }

    fn resume_generator_inner(&mut self, state: &Shared<IteratorState>) -> Result<Option<Value>> {
        // 消费者取消时，生成器在下一 yield/恢复点协作退出。
        self.fail_if_current_task_cancelled()?;
        loop {
            let (func, locals, name_map, local_consts, pc, exhausted, yield_from) = {
                let st = state.borrow();
                let IteratorKind::Generator {
                    func,
                    locals,
                    name_map,
                    local_consts,
                    pc,
                    exhausted,
                    yield_from,
                    ..
                } = &st.kind
                else {
                    return Err(RuntimeError::msg(
                        "internal: resume_generator on non-generator",
                    ));
                };
                (
                    func.clone(),
                    locals.clone(),
                    name_map.clone(),
                    local_consts.clone(),
                    *pc,
                    *exhausted,
                    yield_from.clone(),
                )
            };
            if exhausted {
                return Ok(None);
            }
            if let Some(yf) = yield_from {
                if let Some(v) = self.advance_iterator(&yf)? {
                    return Ok(Some(v));
                }
                if let IteratorKind::Generator { yield_from, .. } = &mut state.borrow_mut().kind {
                    *yield_from = None;
                }
                continue;
            }

            let stack_base = self.stack_sp;
            let stop_depth = self.user_call_frames.len();
            self.generator_run.push(GeneratorRunFrame {
                stop_try: self.try_stack.len(),
                stop_iters: self.iterators.len(),
                stop_fast_ret: self.fast_ret_sp,
                stop_ucf: self.user_call_frames.len(),
                stop_stack: self.stack_sp,
            });
            self.restore_generator_pause(state);
            self.active_generator = Some(state.clone());
            self.generator_resuming = true;

            if func.track_frames() {
                let call_line = self.current_line();
                self.func_frames.push(FuncFrame {
                    name: func.name.clone(),
                    file: self.source_file.clone(),
                    line: call_line,
                });
            }
            self.func_stack.push(func.clone());
            self.name_to_slot.push(name_map);
            self.locals_stack.push(locals);
            self.local_consts.push(local_consts);
            let saved_lw_depth = self.lw_depth;
            let saved_lw_base = self.lw_base;
            let saved_caps = self.enter_function_caps(&func);
            self.lw_depth = 0;
            self.user_call_frames.push(UserCallFrame {
                saved_code: Some(self.code.clone()),
                saved_hot_ops: Some(self.hot_ops.clone()),
                saved_hot_args: Some(self.hot_args.clone()),
                saved_pc: self.pc,
                saved_line_map: Some(self.active_line_map.clone()),
                saved_column_map: Some(self.active_column_map.clone()),
                saved_lightweight_func: self.active_lightweight_func.take(),
                func: func.clone(),
                pushed_func_stack: true,
                pushed_name_frame: true,
                locals_base: self.locals_stack.len().saturating_sub(1),
                saved_lw_depth,
                saved_lw_base,
                saved_caps,
            });
            self.code = func.body.clone();
            validate_function_hot(&func, self.script_global_names.len())?;
            self.hot_ops = func.hot.ops.clone();
            self.hot_args = func.hot.args.clone();
            self.active_line_map = func.line_map.clone();
            self.active_column_map = func.column_map.clone();
            self.pc = pc;

            let result = self.run_interpreter(Some(stop_depth));
            self.generator_resuming = false;
            self.active_generator = None;

            let result = match result {
                Ok(r) => r,
                Err(e) => {
                    if let Some(ctx) = self.generator_run.pop() {
                        self.try_stack.truncate(ctx.stop_try);
                        self.iterators.truncate(ctx.stop_iters);
                        if self.fast_ret_sp > ctx.stop_fast_ret {
                            self.fast_ret_sp = ctx.stop_fast_ret;
                        }
                    }
                    // resume 时压入了生成器帧；异常穿出生成器时必须自行展开，
                    // 否则 locals/name/func 栈仍停在生成器帧，调用者执行会错位。
                    if let Some(frame) = self.user_call_frames.pop() {
                        self.leave_scope();
                        if frame.pushed_func_stack {
                            self.func_stack.pop();
                        }
                        if frame.func.track_frames() {
                            self.func_frames.pop();
                        }
                        self.restore_user_call_frame(frame);
                    }
                    self.op_truncate(stack_base);
                    // 生成器出错后视为终止，后续 resume 直接返回 None。
                    if let IteratorKind::Generator { exhausted, .. } = &mut state.borrow_mut().kind
                    {
                        *exhausted = true;
                    }
                    return Err(e);
                }
            };

            match result {
                InterpreterResult::Yielded(v) => {
                    self.op_truncate(stack_base);
                    return Ok(Some(v));
                }
                InterpreterResult::Value(_) => {
                    let _ = self.generator_run.pop();
                    if let IteratorKind::Generator { exhausted, .. } = &mut state.borrow_mut().kind
                    {
                        *exhausted = true;
                    }
                    self.op_truncate(stack_base);
                    return Ok(None);
                }
                InterpreterResult::Suspended => {
                    let _ = self.generator_run.pop();
                    return Err(RuntimeError::msg(
                        "internal error: generator suspended via task scheduler",
                    ));
                }
                InterpreterResult::DebugBreak => {
                    let _ = self.generator_run.pop();
                    return Err(RuntimeError::msg(
                        "internal error: debug break inside generator",
                    ));
                }
            }
        }
    }

    pub(super) fn restore_generator_pause(&mut self, state: &Shared<IteratorState>) {
        let Some(ctx) = self.generator_run.last() else {
            return;
        };
        let stop_try = ctx.stop_try;
        let stop_iters = ctx.stop_iters;
        let stop_fast_ret = ctx.stop_fast_ret;
        let stop_ucf = ctx.stop_ucf;
        let stop_stack = ctx.stop_stack;
        let (tries, iters, fast) = {
            let mut st = state.borrow_mut();
            let IteratorKind::Generator {
                paused_try,
                paused_iters,
                paused_fast_ret,
                ..
            } = &mut st.kind
            else {
                return;
            };
            (
                std::mem::take(paused_try),
                std::mem::take(paused_iters),
                std::mem::take(paused_fast_ret),
            )
        };
        debug_assert_eq!(self.try_stack.len(), stop_try);
        debug_assert_eq!(self.iterators.len(), stop_iters);
        for f in tries {
            self.try_stack.push(TryFrame {
                catch_pc: f.catch_pc,
                else_pc: f.else_pc,
                end_pc: f.end_pc,
                user_call_depth: f.user_call_depth.saturating_add(stop_ucf),
                stack_sp: f.stack_sp.saturating_add(stop_stack),
                iterators_len: f.iterators_len.saturating_add(stop_iters),
                fast_ret_sp: f.fast_ret_sp.saturating_add(stop_fast_ret),
            });
        }
        for it in iters {
            self.iterators.push(ActiveIter { state: it });
        }
        for pc in fast {
            if self.fast_ret_sp >= self.fast_ret_pcs.len() {
                self.fast_ret_pcs.push(pc);
            } else {
                self.fast_ret_pcs[self.fast_ret_sp] = pc;
            }
            self.fast_ret_sp += 1;
        }
    }

    pub(super) fn capture_generator_pause(&mut self) -> Result<()> {
        let Some(state) = self.active_generator.clone() else {
            return Err(RuntimeError::msg(
                "internal: yield without active generator",
            ));
        };
        let ctx = self
            .generator_run
            .pop()
            .ok_or_else(|| RuntimeError::msg("internal: generator pause without resume frame"))?;
        let locals = self
            .locals_stack
            .last()
            .cloned()
            .ok_or_else(|| RuntimeError::msg("internal: generator missing locals"))?;
        let name_map = self.name_to_slot.last().cloned().flatten();
        let local_consts = self.local_consts.last().cloned().unwrap_or_default();
        let pc = self.pc;

        let mut paused_try = Vec::new();
        if self.try_stack.len() > ctx.stop_try {
            let mut ts = self.try_stack.split_off(ctx.stop_try);
            for f in &mut ts {
                paused_try.push(GeneratorTryFrame {
                    catch_pc: f.catch_pc,
                    else_pc: f.else_pc,
                    end_pc: f.end_pc,
                    user_call_depth: f.user_call_depth.saturating_sub(ctx.stop_ucf),
                    stack_sp: f.stack_sp.saturating_sub(ctx.stop_stack),
                    iterators_len: f.iterators_len.saturating_sub(ctx.stop_iters),
                    fast_ret_sp: f.fast_ret_sp.saturating_sub(ctx.stop_fast_ret),
                });
            }
        }
        let paused_iters = if self.iterators.len() > ctx.stop_iters {
            self.iterators
                .split_off(ctx.stop_iters)
                .into_iter()
                .map(|a| a.state)
                .collect()
        } else {
            Vec::new()
        };
        let paused_fast_ret = if self.fast_ret_sp > ctx.stop_fast_ret {
            let pcs = self.fast_ret_pcs[ctx.stop_fast_ret..self.fast_ret_sp].to_vec();
            self.fast_ret_sp = ctx.stop_fast_ret;
            pcs
        } else {
            Vec::new()
        };

        if let IteratorKind::Generator {
            locals: l,
            name_map: nm,
            local_consts: lc,
            pc: p,
            paused_try: pt,
            paused_iters: pi,
            paused_fast_ret: pf,
            ..
        } = &mut state.borrow_mut().kind
        {
            *l = locals;
            *nm = name_map;
            *lc = local_consts;
            *p = pc;
            *pt = paused_try;
            *pi = paused_iters;
            *pf = paused_fast_ret;
        }

        let frame = self
            .user_call_frames
            .pop()
            .ok_or_else(|| RuntimeError::msg("internal: generator missing call frame"))?;
        self.locals_stack.pop();
        self.name_to_slot.pop();
        self.local_consts.pop();
        if frame.pushed_func_stack {
            self.func_stack.pop();
        }
        if frame.func.track_frames() {
            self.func_frames.pop();
        }
        self.restore_user_call_frame(frame);
        Ok(())
    }

    pub(super) fn generator_yield_value(&mut self, v: Value) -> Result<()> {
        if !self.generator_resuming {
            return Err(RuntimeError::msg(
                "`yield` is only valid inside a generator function or do",
            ));
        }
        self.capture_generator_pause()?;
        self.pending_gen_yield = Some(v);
        Ok(())
    }

    pub(super) fn generator_yield_from(&mut self, iterable: Value) -> Result<()> {
        if !self.generator_resuming {
            return Err(RuntimeError::msg(
                "`yield from` is only valid inside a generator function or do",
            ));
        }
        let iter = self.to_iterator_shared(&iterable)?;
        // 内层生成器的 resume 会改写 active_generator / generator_resuming，需保存外层。
        let saved_active = self.active_generator.clone();
        let saved_resuming = self.generator_resuming;
        if let Some(v) = self.advance_iterator(&iter)? {
            self.active_generator = saved_active.clone();
            self.generator_resuming = saved_resuming;
            if let Some(state) = &saved_active
                && let IteratorKind::Generator { yield_from, .. } = &mut state.borrow_mut().kind
            {
                *yield_from = Some(iter);
            }
            self.capture_generator_pause()?;
            self.pending_gen_yield = Some(v);
        } else {
            self.active_generator = saved_active;
            self.generator_resuming = saved_resuming;
            // 空可迭代：继续执行下一条指令。
        }
        Ok(())
    }

    pub(crate) fn zip_iterables(&mut self, iterables: Vec<Value>) -> Result<Value> {
        let mut children = Vec::new();
        for it in iterables {
            children.push(self.to_iterator_shared(&it)?);
        }
        Ok(IteratorState::from_zip(children).into_value())
    }
}
