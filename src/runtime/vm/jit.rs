//! JIT 热点统计、native 调用、回退与 scratch 帧管理。

use super::*;

impl Vm {
    /// 当前 `Vm` 的 JIT 统计快照（M0：计数与资格判定）。
    #[must_use]
    pub fn jit_stats(&self) -> crate::jit::JitStats {
        self.jit.stats()
    }

    /// 按触发次数降序返回回退热点 `(函数名, 字节码 PC, 次数)`。
    #[must_use]
    pub fn jit_bail_hotspots(&self) -> Vec<(String, usize, u64)> {
        self.jit.bail_hotspots()
    }

    /// 触发次数最多的回退点 `(函数名, PC, opcode, 次数)`。
    #[must_use]
    pub fn jit_top_bail(&self) -> Option<(String, usize, String, u64)> {
        if self.jit.top_bail_count == 0 {
            None
        } else {
            Some((
                self.jit.top_bail_function.clone(),
                self.jit.top_bail_pc as usize,
                self.jit.top_bail_opcode.clone(),
                self.jit.top_bail_count,
            ))
        }
    }

    /// 当前正在执行代码的所属函数：轻量自调用链看 `active_lightweight_func`，
    /// 模块/重函数看 `func_stack` 顶。
    #[inline]
    pub(super) fn current_code_function(&self) -> Option<&Arc<FunctionObject>> {
        self.active_lightweight_func
            .as_ref()
            .or_else(|| self.func_stack.last())
    }

    /// 默认配置下按函数体大小调低热点阈值：小函数更快编译，大函数保留 1024。
    /// 显式配置的阈值（`OPTIVE_JIT_THRESHOLD` / 测试）始终优先。
    pub(super) fn jit_threshold_for(&self, func: &crate::opcode::FunctionObject) -> u32 {
        let configured = self.jit.config.tier1_threshold;
        if configured != crate::jit::TIER1_DEFAULT_THRESHOLD {
            return configured;
        }
        let len = func.body.len().max(1);
        let scaled = (4096 / len).clamp(16, configured as usize) as u32;
        configured.min(scaled)
    }

    /// 轻量 `CallSelf` 进入时记一次热点调用。
    #[inline]
    pub(super) fn note_jit_call_current(&mut self) {
        if !self.jit.enabled {
            return;
        }
        self.jit.calls = self.jit.calls.saturating_add(1);
        let became_hot = match self.current_code_function() {
            Some(func) => {
                if !func.jit.is_cold() {
                    return;
                }
                let threshold = self.jit_threshold_for(func);
                func.jit.count_call(threshold)
            }
            None => return,
        };
        if !became_hot {
            return;
        }
        if let Some(func) = self.current_code_function().cloned() {
            self.promote_jit_function(&func);
        }
    }

    /// 已知被调函数时记一次热点调用。
    #[inline]
    pub(super) fn note_jit_call_func(&mut self, func: &Arc<FunctionObject>) {
        if !self.jit.enabled {
            return;
        }
        self.jit.calls = self.jit.calls.saturating_add(1);
        if !func.jit.is_cold() {
            return;
        }
        let threshold = self.jit_threshold_for(func);
        if func.jit.count_call(threshold) {
            self.promote_jit_function(func);
        }
    }

    /// 预算耗尽时的循环采样：按当前函数累计，零逐指令开销。
    pub(super) fn note_jit_sample(&mut self) {
        if !self.jit.enabled {
            return;
        }
        self.jit.samples = self.jit.samples.saturating_add(1);
        let pc = self.pc;
        let current = self.current_code_function().cloned();
        let became_hot = match current {
            Some(ref func) => func.jit.sample(pc, self.jit.config.loop_sample_threshold),
            None => {
                if self.jit.script_jit_attempted {
                    return;
                }
                // 顶层脚本变热：只登记意图，编译推迟到下一次 run() 入口（pc==0）。
                // 采样点 pc 已在循环中途，本轮 run 无法再切入 native，此刻编译纯属浪费。
                if self.jit.config.trace && !self.jit.script_jit_hot {
                    eprintln!("jit_event=script_hot pc={pc}");
                }
                self.jit.script_jit_hot = true;
                return;
            }
        };
        if !became_hot {
            return;
        }
        if let Some(func) = current {
            self.promote_jit_function(&func);
        }
    }

    /// 顶层脚本 OSR：热循环采样后把整个脚本合成一个无参函数编译一次。
    /// 只接受没有用户调用/异常/生成器的简单脚本，回退时只有单帧，便于物化。
    pub(super) fn maybe_compile_script(&mut self) {
        self.maybe_compile_script_at(0, 0);
    }

    /// 从指定循环头 PC/入口栈深编译脚本 OSR。
    pub(super) fn maybe_compile_script_at(&mut self, entry_pc: usize, entry_depth: u32) -> bool {
        if self.jit.script_jit_attempted || !self.jit_entry_allowed() {
            return false;
        }
        self.jit.script_jit_attempted = true;
        let rejected = if entry_pc == 0 {
            self.code.iter().any(|ins| {
                matches!(
                    ins,
                    Instruction::Call { .. }
                        | Instruction::CallGlobal { .. }
                        | Instruction::CallSelf { .. }
                        | Instruction::Throw
                        | Instruction::Rethrow
                        | Instruction::EnterTry { .. }
                )
            })
        } else {
            // 循环头 OSR 允许普通 Call / 内建 CallGlobal 作为单帧冷回退；
            // 若 CallGlobal 当前已指向已编译 native 用户函数，则可能产生嵌套
            // native 帧回退，保守拒绝本次 OSR。
            self.code.iter().any(|ins| match ins {
                Instruction::CallGlobal { global_idx, .. } => matches!(
                    self.load_script_global_in(None, *global_idx),
                    Ok(Value::Function(func)) if func.jit.entry_compiled().is_some()
                ),
                Instruction::CallSelf { .. }
                | Instruction::Throw
                | Instruction::Rethrow
                | Instruction::EnterTry { .. } => true,
                _ => false,
            })
        };
        if rejected {
            if self.jit.config.trace {
                eprintln!("jit_event=script_osr status=skip reason=unsupported-opcode");
            }
            return false;
        }
        let mut body = self.code.as_ref().clone();
        body.push(Instruction::Ret);
        let n = body.len();
        let mut func = FunctionObject::new("<script-osr>", Vec::new(), body);
        func.entry_pc = entry_pc;
        func.frame_slots = self.script_frame_slots;
        func.fast_locals = self.script_frame_slots;
        func.hot_call_argc = 0;
        func.flags =
            crate::opcode::FuncFlags::pack(true, false, false, false, false, false, false, false);
        func.line_map = Arc::new(vec![0; n]);
        func.column_map = Arc::new(vec![0; n]);
        let func = Arc::new(func);
        match crate::jit::compile_function_at(&func, entry_pc, entry_depth, entry_pc > 0) {
            Ok(compiled) => {
                func.jit.install_compiled(compiled);
                self.jit.script_jit = Some(func);
                self.gc.bump_jit_epoch();
                self.jit.compiled = self.jit.compiled.saturating_add(1);
                if self.jit.config.trace {
                    eprintln!("jit_event=script_osr status=compiled");
                }
                true
            }
            Err(reason) => {
                if self.jit.config.trace {
                    eprintln!("jit_event=script_osr status=unsupported reason={reason}");
                }
                false
            }
        }
    }

    /// 尝试从顶层脚本入口进入 native；未编译或状态不可内联时返回 `None`，
    /// 让解释器照常执行。回退时恢复脚本快局部与操作数栈后继续解释。
    pub(super) fn try_jit_script_call(&mut self) -> Option<Result<Value>> {
        self.try_jit_script_call_at(0, 0)
    }

    /// 尝试在指定循环头（含入口栈深）进入已编译的脚本 OSR。
    pub(super) fn try_jit_script_call_at(
        &mut self,
        entry_pc: usize,
        entry_depth: u32,
    ) -> Option<Result<Value>> {
        if !self.jit_entry_allowed() || self.pc != entry_pc {
            return None;
        }
        let func = self.jit.script_jit.clone()?;
        if func.entry_pc != entry_pc {
            if self.jit.config.trace {
                eprintln!(
                    "jit_event=script_enter_skip reason=entry func={} want={entry_pc}",
                    func.entry_pc
                );
            }
            return None;
        }
        let Some(compiled) = func.jit.entry_compiled().cloned() else {
            if self.jit.config.trace {
                eprintln!("jit_event=script_enter_skip reason=not_compiled");
            }
            return None;
        };
        let slots = self.script_frame_slots;
        let frame_slots = compiled.frame_slots as usize;
        if slots > frame_slots || self.stack_sp != entry_depth as usize {
            if self.jit.config.trace {
                eprintln!(
                    "jit_event=script_enter_skip reason=shape slots={slots} frame_slots={frame_slots} sp={} depth={entry_depth}",
                    self.stack_sp
                );
            }
            return None;
        }
        if !self.jit_prepare_scratch(&compiled, 0, 1) {
            if self.jit.config.trace {
                eprintln!("jit_event=script_enter_skip reason=scratch");
            }
            return None;
        }
        let mut non_inline: Vec<(usize, StackVal)> = Vec::new();
        for i in 0..slots {
            let jv = match self.script_fast_slot(i) {
                Some(sv) => match stackval_to_jitval(sv) {
                    Some(jv) => jv,
                    None => {
                        // 模块/容器等不可内联值不参与 native 热循环；先以
                        // JIT_NONE 占位，回退时若该槽未被 native 改写则恢复原值。
                        non_inline.push((i, sv.clone()));
                        crate::jit::values::JIT_NONE
                    }
                },
                // 未激活/尚未分配的脚本槽在解释器里也等价于 Empty。
                None => crate::jit::values::JIT_NONE,
            };
            self.jit.scratch.frames[i] = jv;
        }
        for i in 0..entry_depth as usize {
            let Some(jv) = stackval_to_jitval(&self.stack[i]) else {
                if self.jit.config.trace {
                    eprintln!("jit_event=script_enter_skip reason=stack slot={i}");
                }
                return None;
            };
            self.jit.scratch.frames[frame_slots + i] = jv;
        }
        self.jit.scratch.lens[0] = u64::from(entry_depth);
        if self.jit.config.trace {
            eprintln!(
                "jit_event=script_enter entry={entry_pc} depth={entry_depth} slots={slots} frames={:?}",
                &self.jit.scratch.frames[..frame_slots + entry_depth as usize]
            );
        }
        self.jit_set_frame_env(0, None);
        self.jit.enters = self.jit.enters.saturating_add(1);
        match self.jit_invoke(&compiled, crate::jit::values::JIT_FRAME_GLOBAL_LIGHT) {
            JitInvokeOutcome::Returned(value) => {
                let value = crate::jit::values::jitval_to_value(value)?;
                func.jit.note_native_success();
                self.op_clear();
                self.pc = self.code.len();
                Some(Ok(value))
            }
            JitInvokeOutcome::Bailed { total } | JitInvokeOutcome::DepthOverflow { total } => {
                self.jit.bails = self.jit.bails.saturating_add(1);
                if total != 1 {
                    return Some(Err(RuntimeError::msg(
                        "jit internal error: script OSR produced nested frames",
                    )));
                }
                let stride = self.jit.scratch.frame_stride;
                let saved: Vec<u64> = self.jit.scratch.frames[..stride].to_vec();
                let stack_len = self.jit.scratch.lens[0] as usize;
                let stack: Vec<u64> = self.jit.scratch.stacks[..stack_len].to_vec();
                let pc = self.jit.scratch.pcs[0] as usize;
                for (i, jv) in saved.into_iter().enumerate() {
                    if i >= slots {
                        break;
                    }
                    if let Some((_, original)) = non_inline.iter().find(|(slot, _)| *slot == i) {
                        self.lw_slots[i] = if jv == crate::jit::values::JIT_NONE {
                            original.clone()
                        } else {
                            jitval_to_stackval(jv)?
                        };
                    } else {
                        self.lw_slots[i] = jitval_to_stackval(jv)?;
                    }
                }
                self.op_clear();
                for jv in stack {
                    self.op_push(jitval_to_stackval(jv)?);
                }
                self.pc = pc;
                self.record_jit_bail(&func, pc);
                // 如果 native 段是在循环正常结束后的冷指令处回退（pc 越过回边），
                // 允许后续新的顶层热循环再次触发循环头 OSR；若在循环体内部回退，
                // 则保持 attempted，避免同一循环反复编译/回退。
                let backedge = func
                    .body
                    .iter()
                    .enumerate()
                    .filter(|(index, ins)| {
                        matches!(ins, Instruction::Goto(target) if *target == entry_pc && *index >= entry_pc)
                    })
                    .map(|(index, _)| index)
                    .max();
                if entry_pc > 0 && backedge.is_some_and(|backedge| pc > backedge) {
                    self.jit.script_jit = None;
                    self.jit.script_jit_attempted = false;
                    self.jit.script_jit_hot = false;
                }
                None
            }
            JitInvokeOutcome::Corrupt(message) => Some(Err(RuntimeError::msg(format!(
                "jit internal error: {message}"
            )))),
        }
    }

    /// 一次性脚本的循环头 OSR：采样后在 `H_GOTO` 回跳点编译并进入 native。
    /// 入口深度直接取当前解释器操作数栈深，避免对任意前缀做栈分析。
    pub(super) fn try_script_osr_at_loop_header(&mut self) -> Option<Result<Value>> {
        if !self.jit.script_jit_hot
            || self.jit.script_jit_attempted
            || self.current_code_function().is_some()
            || !self.jit_entry_allowed()
        {
            return None;
        }
        let entry_pc = self.pc;
        let entry_depth = u32::try_from(self.stack_sp).unwrap_or(u32::MAX);
        let compiled = self.maybe_compile_script_at(entry_pc, entry_depth);
        self.jit.script_jit_hot = false;
        if !compiled {
            return None;
        }
        self.try_jit_script_call_at(entry_pc, entry_depth)
    }

    /// 记录一次顶层 native 调用的回退；连续回退过多时停用该函数 native 入口
    /// 并推进共享 JIT 纪元使调用点 IC 失效。
    pub(super) fn record_jit_bail(&mut self, func: &Arc<FunctionObject>, pc: usize) {
        if !self.jit.enabled {
            return;
        }
        let opcode = func
            .body
            .get(pc)
            .map(crate::jit::lower::opcode_name)
            .unwrap_or_else(|| "?".to_string());
        let count = {
            let entry = self
                .jit
                .bail_hotspots
                .entry((func.name.clone(), pc))
                .or_insert(0);
            *entry = entry.saturating_add(1);
            *entry
        };
        if count > self.jit.top_bail_count {
            self.jit.top_bail_count = count;
            self.jit.top_bail_pc = u64::try_from(pc).unwrap_or(u64::MAX);
            self.jit.top_bail_function.clone_from(&func.name);
            self.jit.top_bail_opcode.clone_from(&opcode);
        }
        if self.jit.config.trace {
            eprintln!(
                "jit_event=bail name={} pc={} opcode={} count={} bails={}",
                func.name,
                pc,
                opcode,
                count,
                func.jit.bails().saturating_add(1)
            );
        }
        if func.jit.note_bail(pc, crate::jit::BAIL_DEOPT_STREAK) {
            self.jit.deopts = self.jit.deopts.saturating_add(1);
            self.gc.bump_jit_epoch();
            if self.jit.config.trace {
                eprintln!(
                    "jit_event=deopt name={} pc={} bails={}",
                    func.name,
                    pc,
                    func.jit.bails()
                );
            }
        }
    }

    /// 热点升级点：lowering + Cranelift 编译；成功则安装 native 入口并切到 `Compiled`。
    pub(super) fn promote_jit_function(&mut self, func: &Arc<FunctionObject>) {
        self.jit.promotions = self.jit.promotions.saturating_add(1);
        let started = std::time::Instant::now();
        let compiled = crate::jit::compile_function(func);
        let elapsed_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.jit.compile_ns = self.jit.compile_ns.saturating_add(elapsed_ns);
        match compiled {
            Ok(compiled) => {
                func.jit.install_compiled(Arc::clone(&compiled));
                self.gc.bump_jit_epoch();
                self.jit.eligible_hot = self.jit.eligible_hot.saturating_add(1);
                self.jit.compiled = self.jit.compiled.saturating_add(1);
                if self.jit.config.trace {
                    eprintln!(
                        "jit_event=compile name={} calls={} samples={} compile_ns={} frame_slots={} stack_slots={} max_stack={}",
                        func.name,
                        func.jit.calls(),
                        func.jit.samples(),
                        elapsed_ns,
                        compiled.frame_slots,
                        compiled.total_slots - compiled.frame_slots,
                        compiled.max_stack
                    );
                }
            }
            Err(reason) => {
                func.jit.mark_unsupported();
                self.jit.unsupported_hot = self.jit.unsupported_hot.saturating_add(1);
                if self.jit.config.trace {
                    eprintln!(
                        "jit_event=unsupported name={} calls={} samples={} reason={} compile_ns={}",
                        func.name,
                        func.jit.calls(),
                        func.jit.samples(),
                        reason,
                        elapsed_ns
                    );
                }
            }
        }
    }

    /// JIT 入口总开关：配置开启且未挂调试 / 覆盖率 / debug eval 预算。
    #[inline]
    pub(super) fn jit_entry_allowed(&self) -> bool {
        self.jit.enabled
            // Native frames do not switch package capabilities per call. With
            // installed dependencies present, keep execution in the interpreter
            // where every user frame rebuilds its package capability set.
            && self.dep_map.is_empty()
            && !self.debug_active
            && self.debug.is_none()
            && !self.cover_active
            && self.debug_eval_budget.is_none()
    }

    /// 在 scratch 中准备本次 native 调用的缓冲（统一帧跨度、帧数上限）并清零帧 0。
    pub(super) fn jit_prepare_scratch(
        &mut self,
        compiled: &crate::jit::codegen::CompiledFunction,
        argc: usize,
        max_frames: usize,
    ) -> bool {
        use crate::jit::values::JIT_NONE;
        let frame_stride = crate::jit::codegen::frame_stride_limit() as usize;
        let stack_stride = crate::jit::codegen::stack_stride_limit() as usize;
        if frame_stride == 0
            || stack_stride == 0
            || max_frames == 0
            || argc > compiled.frame_slots as usize
            || argc > compiled.total_slots as usize
            || compiled.total_slots as usize > frame_stride
            || compiled.max_stack as usize > stack_stride
        {
            return false;
        }
        let max_frames = max_frames.min(self.jit.frame_capacity.max(1));
        // The native depth guard must use this call's remaining interpreter
        // budget, not the historical scratch capacity (which only grows).
        self.jit.ctx.max_frames = max_frames as u64;
        let frames_len = max_frames * frame_stride;
        let stacks_len = max_frames * stack_stride;
        let relocated;
        {
            let scratch = &mut self.jit.scratch;
            relocated = scratch.frame_stride != frame_stride
                || scratch.stack_stride != stack_stride
                || scratch.frames.len() < frames_len
                || scratch.stacks.len() < stacks_len
                || scratch.pcs.len() < max_frames
                || scratch.lens.len() < max_frames
                || scratch.argcs.len() < max_frames
                || scratch.funcs.len() < max_frames;
            if scratch.frames.len() < frames_len {
                scratch.frames.resize(frames_len, JIT_NONE);
            }
            if scratch.stacks.len() < stacks_len {
                scratch.stacks.resize(stacks_len, JIT_NONE);
            }
            if scratch.pcs.len() < max_frames {
                scratch.pcs.resize(max_frames, 0);
            }
            if scratch.lens.len() < max_frames {
                scratch.lens.resize(max_frames, 0);
            }
            if scratch.argcs.len() < max_frames {
                scratch.argcs.resize(max_frames, 0);
            }
            if scratch.funcs.len() < max_frames {
                scratch.funcs.resize(max_frames, 0);
            }
            scratch.frame_stride = frame_stride;
            scratch.stack_stride = stack_stride;
            scratch.frames[..frame_stride].fill(JIT_NONE);
        }
        if relocated {
            // 预填的 JitCtx 指向 Vec 缓冲区；重新分配后下一次进入必须重新绑定指针。
            self.jit.ctx_ready = false;
        }
        true
    }

    /// 帧深度耗尽时把 scratch 容量翻倍（不超过解释器最大调用深度）。
    pub(super) fn grow_jit_frame_capacity(&mut self) {
        let next = self
            .jit
            .frame_capacity
            .saturating_mul(2)
            .min(self.cached_max_depth.max(1));
        if next <= self.jit.frame_capacity {
            return;
        }
        self.jit.frame_capacity = next;
        self.jit.frame_grows = self.jit.frame_grows.saturating_add(1);
        if self.jit.config.trace {
            eprintln!(
                "jit_event=grow_frames frames={} grows={}",
                next, self.jit.frame_grows
            );
        }
    }

    /// 从操作数栈顶 `argc` 项填入帧 0 局部槽；不可内联表示的实参返回 `false`。
    pub(super) fn jit_fill_frame0_from_stack(&mut self, argc: usize) -> bool {
        let sp = self.stack_sp;
        if sp < argc {
            return false;
        }
        for i in 0..argc {
            let Some(v) = stackval_to_jitval(&self.stack[sp - argc + i]) else {
                return false;
            };
            self.jit.scratch.frames[i] = v;
        }
        true
    }

    /// 从 `call_value` 的实参列表填入帧 0 局部槽。
    pub(super) fn jit_fill_frame0_from_values(&mut self, args: &[Value]) -> bool {
        for (i, arg) in args.iter().enumerate() {
            let Some(v) = crate::jit::values::value_to_jitval(arg) else {
                return false;
            };
            self.jit.scratch.frames[i] = v;
        }
        true
    }

    /// 记录帧 `idx` 的有效模块全局环境；同一环境不重复 clone Arc。
    pub(super) fn jit_set_frame_env(
        &mut self,
        idx: usize,
        env: Option<&std::sync::Arc<crate::opcode::ModuleGlobalEnv>>,
    ) {
        if self.jit.frame_envs.len() <= idx {
            self.jit.frame_envs.resize(idx + 1, None);
        }
        let same = match (&self.jit.frame_envs[idx], env) {
            (Some(existing), Some(incoming)) => std::sync::Arc::ptr_eq(existing, incoming),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.jit.frame_envs[idx] = env.cloned();
        }
    }

    /// 在宿主侧注册（或更新）编译函数的稳定调用目标，返回其地址（给 IC 缓存）。
    pub(super) fn jit_register_target(
        &mut self,
        func: &Arc<FunctionObject>,
        compiled: &crate::jit::codegen::CompiledFunction,
        kind: u64,
        argc: usize,
    ) -> u64 {
        use crate::jit::values::JitCallTarget;
        if let Some((fid, cached_kind, cached_argc, ptr)) = self.jit.last_target
            && fid == compiled.func_id
            && cached_kind == kind
            && cached_argc == argc as u64
        {
            return ptr;
        }
        let target = JitCallTarget {
            entry: compiled.entry as usize as u64,
            func_id: compiled.func_id,
            kind,
            argc: argc as u64,
        };
        // 浅函数每次调用都会走到这里；目标未变化时不重复写 Box 与 HashMap。
        let ptr = match self.jit.call_targets.get(&compiled.func_id) {
            Some(existing)
                if existing.target.entry == target.entry
                    && existing.target.kind == kind
                    && existing.target.argc == target.argc =>
            {
                &*existing.target as *const JitCallTarget as u64
            }
            _ => {
                let entry = self
                    .jit
                    .call_targets
                    .entry(compiled.func_id)
                    .or_insert_with(|| crate::jit::JitCallTargetEntry {
                        func: func.clone(),
                        target: Box::new(target),
                    });
                entry.func = func.clone();
                // 更新稳定 Box 内的字段（地址不变，已缓存进 IC 的指针仍有效）。
                *entry.target = target;
                &*entry.target as *const JitCallTarget as u64
            }
        };
        self.jit.last_target = Some((compiled.func_id, kind, argc as u64, ptr));
        ptr
    }

    /// 确保调用点 IC 与全局访问 IC 缓冲覆盖当前已分配的站点；新槽初始化为未命中。
    pub(super) fn jit_ensure_ic(&mut self) {
        let slots = crate::jit::lower::call_site_limit() as usize;
        let need = slots.max(1).saturating_mul(4);
        let old = self.jit.call_ic.len();
        if old >= need && self.jit.global_ic.len() >= need {
            return;
        }
        let grow = |buf: &mut Vec<u64>| {
            let old = buf.len();
            if old >= need {
                return;
            }
            buf.resize(need, 0);
            let mut slot = old / 4;
            while slot * 4 + 1 < need {
                buf[slot * 4] = u64::MAX;
                buf[slot * 4 + 1] = 0;
                slot += 1;
            }
        };
        grow(&mut self.jit.call_ic);
        grow(&mut self.jit.global_ic);
        self.jit.ctx_ready = false;
    }

    /// 调用 native 入口；`kind` 为根帧入口类型（`JIT_FRAME_*`）。
    /// 返回结果或回退帧数（活跃帧总数，最内层下标 = total - 1）。
    pub(super) fn jit_invoke(
        &mut self,
        compiled: &crate::jit::codegen::CompiledFunction,
        kind: u64,
    ) -> JitInvokeOutcome {
        use crate::jit::values::{JIT_NONE, JIT_STATUS_BAIL, JIT_STATUS_OK};
        self.jit_ensure_ic();
        let epoch_ptr = self.gc.jit_epoch_ptr();
        let global_epoch_ptr = self.gc.global_epoch_ptr();
        let vm_ptr = std::ptr::from_mut(self).cast::<u8>();
        {
            let state = &mut self.jit;
            if !state.ctx_ready {
                {
                    let scratch = &mut state.scratch;
                    let ctx = &mut state.ctx;
                    ctx.frames = scratch.frames.as_mut_ptr();
                    ctx.stacks = scratch.stacks.as_mut_ptr();
                    ctx.pcs = scratch.pcs.as_mut_ptr();
                    ctx.lens = scratch.lens.as_mut_ptr();
                    ctx.argcs = scratch.argcs.as_mut_ptr();
                    ctx.funcs = scratch.funcs.as_mut_ptr();
                    ctx.frame_stride = scratch.frame_stride as u64;
                    ctx.stack_stride = scratch.stack_stride as u64;
                    ctx.call_ic = state.call_ic.as_mut_ptr().cast::<u8>();
                    ctx.global_ic = state.global_ic.as_mut_ptr().cast::<u8>();
                }
                state.ctx_ready = true;
            }
            let ctx = &mut state.ctx;
            ctx.epoch_ptr = epoch_ptr;
            ctx.global_epoch_ptr = global_epoch_ptr;
            ctx.depth = 0;
            ctx.tick = 0;
            ctx.depth_overflow = 0;
            ctx.ret = JIT_NONE;
            ctx.vm = vm_ptr;
        }
        // SAFETY: scratch/IC 缓冲区在本调用期间除非 helper 扩容否则不 realloc；
        // helper 只通过 `ctx.vm` 短暂借用 `Vm`，不会重入 JIT。常驻 ctx 在
        // scratch/IC 扩容时由 `ctx_ready = false` 触发下一次重绑指针。
        let status = (compiled.entry)(std::ptr::addr_of_mut!(self.jit.ctx), kind);
        let ctx = &self.jit.ctx;
        if status == JIT_STATUS_OK {
            JitInvokeOutcome::Returned(ctx.ret)
        } else if status == JIT_STATUS_BAIL {
            let total = ctx.depth as usize;
            let limit = ctx.max_frames as usize;
            if total == 0 || total > limit {
                JitInvokeOutcome::Corrupt(format!("bad bail depth {total} (max_frames={limit})"))
            } else if ctx.depth_overflow != 0 {
                JitInvokeOutcome::DepthOverflow { total }
            } else {
                JitInvokeOutcome::Bailed { total }
            }
        } else {
            JitInvokeOutcome::Corrupt(format!("unknown status {status}"))
        }
    }

    /// 解释器调用点进入已编译的轻量函数（`Call` / `CallGlobal` 轻量路径）。
    /// 调用方已设置 `self.pc = call_pc + 1`，实参在操作数栈顶 `argc` 项。
    #[inline]
    pub(super) fn try_jit_light_call(
        &mut self,
        func: &Arc<FunctionObject>,
        argc: usize,
        call_pc: usize,
    ) -> Option<HotFlow> {
        if !self.jit_entry_allowed() || !func.lightweight() {
            return None;
        }
        let compiled = func.jit.entry_compiled()?;
        if self.stack_sp < argc
            || self.lw_depth >= self.cached_max_depth
            || self.user_call_frames.len() >= self.cached_max_depth
        {
            return None;
        }
        let base = self.lw_depth.max(self.user_call_frames.len());
        let max_frames = self.cached_max_depth - base;
        if !self.jit_prepare_scratch(compiled, argc, max_frames)
            || !self.jit_fill_frame0_from_stack(argc)
        {
            return None;
        }
        if let Some(env) = func.module_env.as_ref() {
            self.jit_set_frame_env(0, Some(env));
        } else {
            let env = self.active_module_env_arc();
            self.jit_set_frame_env(0, env.as_ref());
        }
        self.jit_register_target(
            func,
            compiled,
            crate::jit::values::JIT_FRAME_GLOBAL_LIGHT,
            argc,
        );
        self.note_jit_call_func(func);
        self.jit.enters = self.jit.enters.saturating_add(1);
        match self.jit_invoke(compiled, crate::jit::values::JIT_FRAME_GLOBAL_LIGHT) {
            JitInvokeOutcome::Returned(value) => {
                let Some(sv) = jitval_to_stackval(value) else {
                    self.set_hot_error(RuntimeError::msg(
                        "jit internal error: invalid return value",
                    ));
                    return Some(HotFlow::Fail);
                };
                func.jit.note_native_success();
                self.op_truncate(self.stack_sp - argc);
                self.op_push(sv);
                Some(HotFlow::Cont)
            }
            JitInvokeOutcome::DepthOverflow { total } => {
                self.jit.bails = self.jit.bails.saturating_add(1);
                self.jit.depth_bails = self.jit.depth_bails.saturating_add(1);
                self.grow_jit_frame_capacity();
                match self.materialize_jit_bail(func, JitRootEntry::Light, call_pc, argc, total) {
                    Ok(()) => Some(HotFlow::Switched),
                    Err(e) => {
                        self.set_hot_error(e);
                        Some(HotFlow::Fail)
                    }
                }
            }
            JitInvokeOutcome::Bailed { total } => {
                self.jit.bails = self.jit.bails.saturating_add(1);
                let bail_pc = self.jit.scratch.pcs[total - 1] as usize;
                match self.materialize_jit_bail(func, JitRootEntry::Light, call_pc, argc, total) {
                    Ok(()) => {
                        self.record_jit_bail(func, bail_pc);
                        Some(HotFlow::Switched)
                    }
                    Err(e) => {
                        self.set_hot_error(e);
                        Some(HotFlow::Fail)
                    }
                }
            }
            JitInvokeOutcome::Corrupt(message) => {
                self.set_hot_error(RuntimeError::msg(format!("jit internal error: {message}")));
                Some(HotFlow::Fail)
            }
        }
    }

    /// 轻量 `CallSelf` 调用点进入已编译函数。实参在操作数栈顶 `argc` 项。
    #[inline]
    pub(super) fn try_jit_self_call(&mut self, argc: usize, call_pc: usize) -> Option<HotFlow> {
        if !self.jit_entry_allowed() {
            return None;
        }
        let func = self.current_code_function()?.clone();
        if !func.lightweight() || self.stack_sp < argc {
            return None;
        }
        let compiled = func.jit.entry_compiled()?;
        if self.lw_depth >= self.cached_max_depth {
            return None;
        }
        let max_frames = self.cached_max_depth - self.lw_depth;
        if !self.jit_prepare_scratch(compiled, argc, max_frames)
            || !self.jit_fill_frame0_from_stack(argc)
        {
            return None;
        }
        if let Some(env) = func.module_env.as_ref() {
            self.jit_set_frame_env(0, Some(env));
        } else {
            let env = self.active_module_env_arc();
            self.jit_set_frame_env(0, env.as_ref());
        }
        self.jit_register_target(&func, compiled, crate::jit::values::JIT_FRAME_SELF, argc);
        self.note_jit_call_current();
        self.jit.enters = self.jit.enters.saturating_add(1);
        match self.jit_invoke(compiled, crate::jit::values::JIT_FRAME_SELF) {
            JitInvokeOutcome::Returned(value) => {
                let Some(sv) = jitval_to_stackval(value) else {
                    self.set_hot_error(RuntimeError::msg(
                        "jit internal error: invalid return value",
                    ));
                    return Some(HotFlow::Fail);
                };
                func.jit.note_native_success();
                self.op_truncate(self.stack_sp - argc);
                self.op_push(sv);
                Some(HotFlow::Cont)
            }
            JitInvokeOutcome::DepthOverflow { total } => {
                self.jit.bails = self.jit.bails.saturating_add(1);
                self.jit.depth_bails = self.jit.depth_bails.saturating_add(1);
                self.grow_jit_frame_capacity();
                match self.materialize_jit_bail(&func, JitRootEntry::SelfRec, call_pc, argc, total)
                {
                    Ok(()) => Some(HotFlow::Cont),
                    Err(e) => {
                        self.set_hot_error(e);
                        Some(HotFlow::Fail)
                    }
                }
            }
            JitInvokeOutcome::Bailed { total } => {
                self.jit.bails = self.jit.bails.saturating_add(1);
                let bail_pc = self.jit.scratch.pcs[total - 1] as usize;
                match self.materialize_jit_bail(&func, JitRootEntry::SelfRec, call_pc, argc, total)
                {
                    // 同一轻量函数的自调用帧链，外层 `'hot` 循环的 ops 仍有效。
                    Ok(()) => {
                        self.record_jit_bail(&func, bail_pc);
                        Some(HotFlow::Cont)
                    }
                    Err(e) => {
                        self.set_hot_error(e);
                        Some(HotFlow::Fail)
                    }
                }
            }
            JitInvokeOutcome::Corrupt(message) => {
                self.set_hot_error(RuntimeError::msg(format!("jit internal error: {message}")));
                Some(HotFlow::Fail)
            }
        }
    }

    /// 从 `call_value_ex` 的实参列表进入已编译的重函数。
    pub(super) fn try_jit_heavy_call(
        &mut self,
        func: &Arc<FunctionObject>,
        args: &[Value],
    ) -> Result<JitHeavyOutcome> {
        if !self.jit_entry_allowed()
            || func.lightweight()
            || !crate::jit::lower::heavy_jit_callable(func)
            || func.params.len() != args.len()
        {
            return Ok(JitHeavyOutcome::NotTaken);
        }
        let Some(compiled) = func.jit.entry_compiled() else {
            return Ok(JitHeavyOutcome::NotTaken);
        };
        if self.user_call_frames.len() >= self.cached_max_depth {
            return Ok(JitHeavyOutcome::NotTaken);
        }
        let max_frames = self.cached_max_depth - self.user_call_frames.len();
        if !self.jit_prepare_scratch(compiled, args.len(), max_frames)
            || !self.jit_fill_frame0_from_values(args)
        {
            return Ok(JitHeavyOutcome::NotTaken);
        }
        if let Some(env) = func.module_env.as_ref() {
            self.jit_set_frame_env(0, Some(env));
        } else {
            let env = self.active_module_env_arc();
            self.jit_set_frame_env(0, env.as_ref());
        }
        self.jit_register_target(
            func,
            compiled,
            crate::jit::values::JIT_FRAME_GLOBAL_HEAVY,
            args.len(),
        );
        self.note_jit_call_func(func);
        self.jit.enters = self.jit.enters.saturating_add(1);
        match self.jit_invoke(compiled, crate::jit::values::JIT_FRAME_GLOBAL_HEAVY) {
            JitInvokeOutcome::Returned(value) => {
                let Some(value) = crate::jit::values::jitval_to_value(value) else {
                    self.set_hot_error(RuntimeError::msg(
                        "jit internal error: invalid return value",
                    ));
                    return Ok(JitHeavyOutcome::NotTaken);
                };
                func.jit.note_native_success();
                Ok(JitHeavyOutcome::Returned(value))
            }
            JitInvokeOutcome::DepthOverflow { total } => {
                self.jit.bails = self.jit.bails.saturating_add(1);
                self.jit.depth_bails = self.jit.depth_bails.saturating_add(1);
                self.grow_jit_frame_capacity();
                self.materialize_jit_bail(func, JitRootEntry::Heavy, 0, args.len(), total)?;
                Ok(JitHeavyOutcome::Bailed)
            }
            JitInvokeOutcome::Bailed { total } => {
                self.jit.bails = self.jit.bails.saturating_add(1);
                let bail_pc = self.jit.scratch.pcs[total - 1] as usize;
                self.materialize_jit_bail(func, JitRootEntry::Heavy, 0, args.len(), total)?;
                self.record_jit_bail(func, bail_pc);
                Ok(JitHeavyOutcome::Bailed)
            }
            JitInvokeOutcome::Corrupt(message) => {
                Err(RuntimeError::msg(format!("jit internal error: {message}")))
            }
        }
    }

    /// 把一次回退的 JIT native 调用链物化为解释器帧链（轻量帧与重函数帧混合）。
    ///
    /// 记录按帧下标（0 = 最外层进入的帧，`total - 1` = 最内层回退帧）：
    /// - 每帧局部槽在 `scratch.frames[k * frame_stride ..]`；
    /// - 每帧操作数栈快照在 `scratch.stacks[k * stack_stride ..]`；
    /// - 外层帧暂停在 `pcs[k]` 的调用点，其栈快照为「操作数栈前缀 + 实参
    ///   （`argcs[k]` 个）」；最内层帧从 `pcs[k]` 继续。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn materialize_jit_bail(
        &mut self,
        root_func: &Arc<FunctionObject>,
        root_entry: JitRootEntry,
        call_pc: usize,
        argc: usize,
        total: usize,
    ) -> Result<()> {
        use crate::jit::values::JIT_NONE;
        if total == 0 {
            return Err(RuntimeError::msg("internal: jit bail empty frame chain"));
        }
        let frame_stride = self.jit.scratch.frame_stride;
        let stack_stride = self.jit.scratch.stack_stride;
        let scratch_ok = frame_stride > 0
            && stack_stride > 0
            && self.jit.scratch.pcs.len() >= total
            && self.jit.scratch.lens.len() >= total
            && self.jit.scratch.argcs.len() >= total
            && self.jit.scratch.funcs.len() >= total
            && self.jit.scratch.frames.len() >= total * frame_stride
            && self.jit.scratch.stacks.len() >= total * stack_stride;
        if !scratch_ok {
            return Err(RuntimeError::msg("internal: jit bail buffers inconsistent"));
        }
        struct FrameMeta {
            func: Arc<FunctionObject>,
            frame_slots: usize,
            lw_slots: usize,
            kind: u64,
            pc: usize,
            len: usize,
            args_k: usize,
        }
        let mut frames: Vec<FrameMeta> = Vec::with_capacity(total);
        {
            let scratch = &self.jit.scratch;
            for k in 0..total {
                let (func_k, frame_slots, lw_slots, kind) = if k == 0 {
                    let compiled =
                        root_func.jit.compiled().cloned().ok_or_else(|| {
                            RuntimeError::msg("internal: jit bail root not compiled")
                        })?;
                    let kind = match root_entry {
                        JitRootEntry::Light => crate::jit::values::JIT_FRAME_GLOBAL_LIGHT,
                        JitRootEntry::SelfRec => crate::jit::values::JIT_FRAME_SELF,
                        JitRootEntry::Heavy => crate::jit::values::JIT_FRAME_GLOBAL_HEAVY,
                    };
                    (
                        root_func.clone(),
                        compiled.frame_slots as usize,
                        compiled.lw_slots as usize,
                        kind,
                    )
                } else {
                    // `funcs[k] = (func_id << 3) | kind`，低 3 位携带本帧入口类型。
                    let packed = scratch.funcs[k];
                    let fid = packed >> 3;
                    let kind = packed & 0x7;
                    let entry = self.jit.call_targets.get(&fid).ok_or_else(|| {
                        RuntimeError::msg("internal: jit bail unknown frame function")
                    })?;
                    let func_k = entry.func.clone();
                    let compiled = func_k.jit.compiled().cloned().ok_or_else(|| {
                        RuntimeError::msg("internal: jit bail frame function not compiled")
                    })?;
                    (
                        func_k,
                        compiled.frame_slots as usize,
                        compiled.lw_slots as usize,
                        kind,
                    )
                };
                let pc = usize::try_from(scratch.pcs[k])
                    .map_err(|_| RuntimeError::msg("internal: jit bail pc overflow"))?;
                let len = usize::try_from(scratch.lens[k])
                    .map_err(|_| RuntimeError::msg("internal: jit bail stack len overflow"))?;
                let args_k = usize::try_from(scratch.argcs[k])
                    .map_err(|_| RuntimeError::msg("internal: jit bail argc overflow"))?;
                if len > stack_stride || (k + 1 < total && args_k > len) {
                    return Err(RuntimeError::msg(
                        "internal: jit bail stack snapshot out of range",
                    ));
                }
                frames.push(FrameMeta {
                    func: func_k,
                    frame_slots,
                    lw_slots,
                    kind,
                    pc,
                    len,
                    args_k,
                });
            }
        }
        let scratch = std::mem::take(&mut self.jit.scratch);
        let result = (|| -> Result<()> {
            if !matches!(root_entry, JitRootEntry::Heavy) {
                if self.stack_sp < argc {
                    return Err(RuntimeError::msg("internal: jit bail missing call args"));
                }
                // 实参已归属 callee 帧槽位，从调用方操作数栈移除。
                self.op_truncate(self.stack_sp - argc);
            }
            // 还原共享操作数栈：prefix_0 ++ prefix_1 ++ ... ++ stack_innermost。
            for (k, meta) in frames.iter().enumerate() {
                let prefix = if k + 1 == total {
                    meta.len
                } else {
                    meta.len - meta.args_k
                };
                let base = k * stack_stride;
                for i in 0..prefix {
                    let v = scratch.stacks[base + i];
                    let Some(sv) = jitval_to_stackval(v) else {
                        return Err(RuntimeError::msg("internal: jit bail stack value invalid"));
                    };
                    self.op_push(sv);
                }
            }
            for (k, meta) in frames.iter().enumerate() {
                let func_k = meta.func.clone();
                let frame_slots = meta.frame_slots;
                let lw_slots = meta.lw_slots;
                let base = k * frame_stride;
                if func_k.lightweight() {
                    let is_root_call = k == 0 && matches!(root_entry, JitRootEntry::Light);
                    let is_self = if k == 0 {
                        matches!(root_entry, JitRootEntry::SelfRec)
                    } else {
                        meta.kind == crate::jit::values::JIT_FRAME_SELF
                    };
                    if is_root_call || (k > 0 && !is_self) {
                        let saved_pc = if k == 0 {
                            self.pc
                        } else {
                            frames[k - 1].pc + 1
                        };
                        self.func_stack.push(func_k.clone());
                        let saved_lightweight =
                            self.active_lightweight_func.replace(func_k.clone());
                        let saved_lw_depth = self.lw_depth;
                        let saved_lw_base = self.lw_base;
                        let saved_caps = self.enter_function_caps(&func_k);
                        self.user_call_frames.push(UserCallFrame {
                            saved_code: None,
                            saved_hot_ops: None,
                            saved_hot_args: None,
                            saved_pc,
                            saved_line_map: None,
                            saved_column_map: None,
                            saved_lightweight_func: saved_lightweight,
                            func: func_k.clone(),
                            pushed_func_stack: true,
                            pushed_name_frame: false,
                            saved_lw_depth,
                            saved_lw_base,
                            saved_caps,
                        });
                    }
                    if is_self {
                        let ret_pc = if k == 0 {
                            call_pc + 1
                        } else {
                            frames[k - 1].pc + 1
                        };
                        self.push_fast_ret(ret_pc);
                    }
                    let base_lw = self.lw_sp;
                    self.push_lw_base(base_lw);
                    self.lw_base = base_lw;
                    self.lw_depth += 1;
                    let need = base_lw + lw_slots;
                    if need > self.lw_slots.len() {
                        self.lw_slots.resize(need, StackVal::Empty);
                    }
                    for i in 0..lw_slots {
                        let v = if i < frame_slots {
                            scratch.frames[base + i]
                        } else {
                            JIT_NONE
                        };
                        let Some(sv) = jitval_to_stackval(v) else {
                            return Err(RuntimeError::msg("internal: jit bail slot value invalid"));
                        };
                        self.lw_slots[base_lw + i] = sv;
                    }
                    self.lw_sp = need;
                    self.lw_entry_pc = func_k.entry_pc;
                    self.lw_frame_slots = func_k.frame_slots;
                } else {
                    // 重函数帧：locals_stack + 完整重函数调用帧。
                    self.func_stack.push(func_k.clone());
                    self.name_to_slot.push(None);
                    self.local_consts.push(LocalConstState::default());
                    let local_len = frame_slots.max(func_k.params.len());
                    let mut locals = self.alloc_local_frame(local_len);
                    for (i, slot) in locals.iter_mut().enumerate() {
                        let v = if i < frame_slots {
                            scratch.frames[base + i]
                        } else {
                            JIT_NONE
                        };
                        let Some(sv) = jitval_to_stackval(v) else {
                            return Err(RuntimeError::msg("internal: jit bail slot value invalid"));
                        };
                        *slot = match sv {
                            StackVal::Empty => Value::None,
                            StackVal::Int(n) => Value::Num(Num::Small(n)),
                            StackVal::Bool(b) => Value::Bool(b),
                            _ => {
                                return Err(RuntimeError::msg(
                                    "internal: jit bail slot value invalid",
                                ));
                            }
                        };
                    }
                    self.locals_stack.push(locals);
                    let saved_pc = if k == 0 {
                        self.pc
                    } else {
                        frames[k - 1].pc + 1
                    };
                    let saved_lw_depth = self.lw_depth;
                    let saved_lw_base = self.lw_base;
                    let saved_caps = self.enter_function_caps(&func_k);
                    self.lw_depth = 0;
                    let saved_lightweight = self.active_lightweight_func.take();
                    self.user_call_frames.push(UserCallFrame {
                        saved_code: Some(self.code.clone()),
                        saved_hot_ops: Some(self.hot_ops.clone()),
                        saved_hot_args: Some(self.hot_args.clone()),
                        saved_pc,
                        saved_line_map: Some(self.active_line_map.clone()),
                        saved_column_map: Some(self.active_column_map.clone()),
                        saved_lightweight_func: saved_lightweight,
                        func: func_k.clone(),
                        pushed_func_stack: true,
                        pushed_name_frame: true,
                        saved_lw_depth,
                        saved_lw_base,
                        saved_caps,
                    });
                    self.code = func_k.body.clone();
                    self.hot_ops = func_k.hot.ops.clone();
                    self.hot_args = func_k.hot.args.clone();
                    self.active_line_map = func_k.line_map.clone();
                    self.active_column_map = func_k.column_map.clone();
                }
            }
            self.pc = frames[total - 1].pc;
            Ok(())
        })();
        self.jit.scratch = scratch;
        result
    }

    /// 当前 native 帧对应的模块全局环境（JIT helper 用）。
    pub(super) fn jit_frame_env(
        &self,
        depth: usize,
    ) -> Option<std::sync::Arc<crate::opcode::ModuleGlobalEnv>> {
        if depth == 0 {
            return None;
        }
        self.jit.frame_envs.get(depth - 1).and_then(Option::clone)
    }

    /// 确保 LoadGlobal IC 覆盖调用点 `site`；新槽以不可能相等的纪元初始化。
    pub(super) fn ensure_global_ic(&mut self, site: usize) {
        let need = site.saturating_add(1).saturating_mul(4);
        let old = self.jit.global_ic.len();
        if old >= need {
            return;
        }
        self.jit.global_ic.resize(need, 0);
        let mut slot = old / 4;
        while slot.saturating_mul(4).saturating_add(1) < need {
            self.jit.global_ic[slot * 4] = u64::MAX;
            self.jit.global_ic[slot * 4 + 1] = 0;
            slot += 1;
        }
    }

    /// 带单值内联缓存的 LoadGlobal：纪元相等时直接返回缓存的 `JitVal`。
    pub(crate) fn jit_load_global_ic(
        &mut self,
        ctx: *mut crate::jit::values::JitCtx,
        site: usize,
        idx: usize,
    ) -> Option<u64> {
        use crate::jit::values::JIT_BAIL;
        let epoch = self.gc.global_epoch();
        self.ensure_global_ic(site);
        // helper 内可能因并发新调用点而扩容全局 IC，刷新常驻 ctx 的基址。
        let global_ic = self.jit.global_ic.as_mut_ptr().cast::<u8>();
        // SAFETY: 调用方传入的 ctx 指向本次 native 调用的有效 JitCtx。
        unsafe {
            (*ctx).global_ic = global_ic;
        }
        let base = site * 4;
        if self.jit.global_ic[base] == epoch {
            self.jit.global_ic_hits = self.jit.global_ic_hits.saturating_add(1);
            let cached = self.jit.global_ic[base + 1];
            return if cached == JIT_BAIL {
                None
            } else {
                Some(cached)
            };
        }
        self.jit.global_ic_misses = self.jit.global_ic_misses.saturating_add(1);
        let value = self.jit_load_global(ctx, idx)?;
        self.jit.global_ic[base] = epoch;
        self.jit.global_ic[base + 1] = value;
        Some(value)
    }

    /// JIT `LoadGlobal` helper：按当前 native 帧的模块环境解析。不可内联返回 `None`。
    pub(crate) fn jit_load_global(
        &mut self,
        ctx: *mut crate::jit::values::JitCtx,
        idx: usize,
    ) -> Option<u64> {
        let depth = unsafe { (*ctx).depth as usize };
        let env = self.jit_frame_env(depth);
        let value = self.load_script_global_in(env.as_deref(), idx).ok()?;
        crate::jit::values::value_to_jitval(&value)
    }

    /// JIT `StoreGlobal` helper：函数帧语义的全局写入；失败返回 `false` 触发回退。
    pub(crate) fn jit_store_global(
        &mut self,
        ctx: *mut crate::jit::values::JitCtx,
        idx: usize,
        val: u64,
    ) -> bool {
        let depth = unsafe { (*ctx).depth as usize };
        let Some(value) = crate::jit::values::jitval_to_value(val) else {
            return false;
        };
        let env = self.jit_frame_env(depth);
        self.store_global_in(env, idx, value).is_ok()
    }

    /// JIT `CallGlobal` 调用点慢路径解析；成功写入 IC 并返回稳定目标指针。
    pub(crate) fn jit_resolve_call_global(
        &mut self,
        ctx: *mut crate::jit::values::JitCtx,
        site: usize,
        global_idx: usize,
        argc: usize,
    ) -> u64 {
        use crate::jit::values::{
            JIT_CALL_IC_SIZE, JIT_FRAME_GLOBAL_HEAVY, JIT_FRAME_GLOBAL_LIGHT, JitCallTarget,
        };
        self.jit.ic_misses = self.jit.ic_misses.saturating_add(1);
        let depth = unsafe { (*ctx).depth as usize };
        if depth == 0 {
            return 0;
        }
        let env = self.jit_frame_env(depth);
        let Ok(value) = self.load_script_global_in(env.as_deref(), global_idx) else {
            return 0;
        };
        let func = match value {
            Value::Function(f) => f,
            Value::Cell(c) => match &*c.borrow() {
                Value::Function(f) => f.clone(),
                _ => return 0,
            },
            _ => return 0,
        };
        let Some(compiled) = func.jit.entry_compiled().cloned() else {
            return 0;
        };
        let kind = if func.lightweight() {
            if func.hot_call_argc == crate::opcode::HOT_CALL_ARGC_NONE
                || func.hot_call_argc as usize != argc
            {
                return 0;
            }
            JIT_FRAME_GLOBAL_LIGHT
        } else {
            if !crate::jit::lower::heavy_jit_callable(&func) || func.params.len() != argc {
                return 0;
            }
            JIT_FRAME_GLOBAL_HEAVY
        };
        let child_env = func.module_env.clone().or(env);
        let target = JitCallTarget {
            entry: compiled.entry as usize as u64,
            func_id: compiled.func_id,
            kind,
            argc: argc as u64,
        };
        let ptr = {
            let entry = self
                .jit
                .call_targets
                .entry(compiled.func_id)
                .or_insert_with(|| crate::jit::JitCallTargetEntry {
                    func: func.clone(),
                    target: Box::new(target),
                });
            entry.func = func.clone();
            *entry.target = target;
            &*entry.target as *const JitCallTarget as u64
        };
        // 子帧下标 = 调用方帧深度。
        self.jit_set_frame_env(depth, child_env.as_ref());
        let slot = site.saturating_mul((JIT_CALL_IC_SIZE as usize) / 8);
        if slot + 1 < self.jit.call_ic.len() {
            let epoch = self.gc.jit_epoch();
            let base = self.jit.call_ic.as_mut_ptr();
            // SAFETY: 已确保 `slot + 1` 在 `call_ic` 长度内且缓冲 8 字节对齐。
            unsafe {
                std::ptr::write(base.add(slot), epoch);
                std::ptr::write(base.add(slot + 1), ptr);
            }
        }
        ptr
    }

    /// JIT 运行时二元运算 helper：与解释器 `step` 同源语义；错误/异常由调用方
    /// 回退解释器重新执行该指令后按原语义抛出。
    pub(crate) fn jit_binary_op(
        &self,
        symbol: crate::jit::ir::RuntimeSymbol,
        a: Value,
        b: Value,
    ) -> Result<Value> {
        use crate::jit::ir::RuntimeSymbol as S;
        let both_num = matches!((&a, &b), (Value::Num(_), Value::Num(_)));
        let scalar = |v: &Value| {
            matches!(
                v,
                Value::Num(_) | Value::Bool(_) | Value::None | Value::Text(_)
            )
        };
        let bail = || RuntimeError::msg("jit: helper bailout");
        match symbol {
            S::Add if both_num => a.add(&b),
            S::Sub if both_num => a.sub(&b),
            S::Mul if both_num => a.mul(&b),
            S::Div if both_num => a.div(&b),
            S::Pow if both_num => a.pow(&b),
            S::Mod if both_num => a.rem(&b),
            S::BitAnd if both_num => a.bitand(&b),
            S::BitOr if both_num => a.bitor(&b),
            S::BitXor if both_num => a.bitxor(&b),
            S::LShift if both_num => a.lshift(&b),
            S::RShift if both_num => a.rshift(&b),
            // 只对纯标量做相等比较；容器 / 结构体的相等与比较可能触发用户代码
            // 或分配，一律回退解释器执行。
            S::Eq if scalar(&a) && scalar(&b) => a.eq(&b).map(Value::Bool),
            S::Ne if scalar(&a) && scalar(&b) => a.eq(&b).map(|eq| Value::Bool(!eq)),
            S::Lt if both_num || matches!((&a, &b), (Value::Text(_), Value::Text(_))) => Ok(
                Value::Bool(compare_values(&a, &b)? == std::cmp::Ordering::Less),
            ),
            S::Le if both_num || matches!((&a, &b), (Value::Text(_), Value::Text(_))) => Ok(
                Value::Bool(compare_values(&a, &b)? != std::cmp::Ordering::Greater),
            ),
            S::Gt if both_num || matches!((&a, &b), (Value::Text(_), Value::Text(_))) => Ok(
                Value::Bool(compare_values(&a, &b)? == std::cmp::Ordering::Greater),
            ),
            S::Ge if both_num || matches!((&a, &b), (Value::Text(_), Value::Text(_))) => Ok(
                Value::Bool(compare_values(&a, &b)? != std::cmp::Ordering::Less),
            ),
            S::Neg | S::Not => Err(bail()),
            _ => Err(bail()),
        }
    }

    /// JIT 运行时一元运算 helper（只处理无副作用的内联表示标量，其余回退）。
    pub(crate) fn jit_unary_op(
        &self,
        symbol: crate::jit::ir::RuntimeSymbol,
        a: Value,
    ) -> Result<Value> {
        use crate::jit::ir::RuntimeSymbol as S;
        let bail = || RuntimeError::msg("jit: helper bailout");
        match symbol {
            S::Neg | S::Invert if matches!(a, Value::Num(_)) => {
                if matches!(symbol, S::Invert) {
                    a.invert()
                } else {
                    a.neg()
                }
            }
            S::Not => match a {
                Value::Bool(b) => Ok(Value::Bool(!b)),
                _ => Err(bail()),
            },
            S::TruthyNot => match a {
                Value::None => Ok(Value::Bool(true)),
                Value::Bool(b) => Ok(Value::Bool(!b)),
                Value::Num(Num::Small(n)) => Ok(Value::Bool(n == 0)),
                _ => Err(bail()),
            },
            _ => Err(bail()),
        }
    }

    /// JIT 循环头安全点：按 `work` 条指令扣预算；预算耗尽时复用解释器的
    /// 采样 / GC 轮询 / 让出逻辑。返回 `true` 表示需要回退解释器让出或挂起。
    pub(crate) fn jit_safepoint(&mut self, work: u64) -> bool {
        self.jit.safepoints = self.jit.safepoints.saturating_add(1);
        let work = usize::try_from(work).unwrap_or(1).max(1);
        if self.budget_left > work {
            self.budget_left -= work;
            return false;
        }
        self.budget_left = clamp_suspend_budget(self.suspend_budget);
        self.note_jit_sample();
        if self.metrics_active {
            crate::metrics::sample(self);
        }
        if self.mn_parallel {
            self.poll_gc_safepoint();
            if self.mn_primary && self.mn.gc_request_pending() {
                self.maybe_auto_gc();
            }
        }
        if self
            .host_cancel
            .as_ref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
        {
            return true;
        }
        if self.fire_expired_timeout() {
            self.pending_timeout = true;
            return true;
        }
        if !self.should_timeslice_preempt() {
            return false;
        }
        if self.task_ctx.is_some() {
            self.pending_suspend = true;
            true
        } else if self.mn_parallel || !self.ready_tasks.is_empty() {
            self.pending_main_yield = true;
            true
        } else {
            // 单线程且没有其它就绪任务：没有可让出的对象，继续 native 执行。
            // 解释器 tick_budget 同样不会在此情形挂起；JIT 安全点不应因此回退。
            false
        }
    }
}
