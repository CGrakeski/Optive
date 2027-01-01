//! 解释器主循环、单步执行、异常分发与错误提升。

use super::support::*;
use super::*;

impl Vm {
    pub(super) fn run_interpreter(
        &mut self,
        until_depth: Option<usize>,
    ) -> Result<InterpreterResult> {
        self.ensure_op_stack(256);
        'outer: loop {
            // A lightweight call owns all execution arrays through one
            // FunctionObject Arc. Module/heavy code keeps the legacy pair.
            let lightweight_owner = self.active_lightweight_func.clone();
            let module_hot = if lightweight_owner.is_none() {
                Some((Arc::clone(&self.hot_ops), Arc::clone(&self.hot_args)))
            } else {
                None
            };
            let (ops, args) = if let Some(func) = lightweight_owner.as_ref() {
                (func.hot.ops.as_ref(), func.hot.args.as_ref())
            } else {
                let (hot_ops, hot_args) = module_hot.as_ref().expect("module hot owners");
                (hot_ops.as_ref(), hot_args.as_ref())
            };
            let code_len = ops.len();

            'hot: loop {
                // Skip debug branches when inactive (empty/nested loop microbench path).
                if self.debug_active {
                    if self.debug_break_requested && self.task_ctx.is_none() {
                        self.debug_break_requested = false;
                        return Ok(InterpreterResult::DebugBreak);
                    }
                    if let Some(r) = self.check_debug_pause() {
                        return Ok(r);
                    }
                }
                if self.cover_active {
                    crate::coverage::record_hit(self);
                }
                if self.pending_suspend || self.nested_user_call_suspended {
                    return self.take_task_suspend();
                }
                let pc = self.pc;
                if pc >= code_len {
                    break 'hot;
                }
                if let Some(remaining) = self.debug_eval_budget.as_mut() {
                    if *remaining == 0 {
                        return Err(RuntimeError::msg(
                            "debug evaluate instruction budget exceeded",
                        ));
                    }
                    *remaining -= 1;
                }
                match self.dispatch_hot_u8(ops, args, pc) {
                    // Cont first, no guard: empty/nested loops hit this every insn.
                    HotFlow::Cont => continue 'hot,
                    HotFlow::Fail => {
                        self.hot_failed = false;
                        let e = self
                            .hot_error
                            .take()
                            .unwrap_or_else(|| RuntimeError::msg("hot path error"));
                        if self.handle_or_promote_error(&e)? {
                            continue 'outer;
                        }
                        self.record_error_stack();
                        self.unwind_user_calls_on_error()?;
                        return self.finish_uncaught(e);
                    }
                    HotFlow::PendingRet => {
                        if let Some(result) = self.finish_pending_return(until_depth)? {
                            return Ok(result);
                        }
                        continue 'outer;
                    }
                    HotFlow::Switched => {
                        self.tick_budget();
                        if self.pending_timeout {
                            self.pending_timeout = false;
                            let e = self.timeout_failure();
                            if self.handle_or_promote_error(&e)? {
                                continue 'outer;
                            }
                            self.record_error_stack();
                            self.unwind_user_calls_on_error()?;
                            return self.finish_uncaught(e);
                        }
                        if self.pending_suspend || self.nested_user_call_suspended {
                            return self.take_task_suspend();
                        }
                        if self.pending_main_yield {
                            self.pending_main_yield = false;
                            if let Err(e) = self.scheduler_yield() {
                                if self.handle_or_promote_error(&e)? {
                                    continue 'outer;
                                }
                                self.record_error_stack();
                                self.unwind_user_calls_on_error()?;
                                return self.finish_uncaught(e);
                            }
                        }
                        continue 'outer;
                    }
                    HotFlow::ScriptOsr => {
                        if let Some(result) = self.try_script_osr_at_loop_header() {
                            return result.map(|value| InterpreterResult::Value(Some(value)));
                        }
                        continue 'outer;
                    }
                    HotFlow::Cold => {
                        if let Err(e) = self.step() {
                            if self.handle_or_promote_error(&e)? {
                                continue 'outer;
                            }
                            self.record_error_stack();
                            self.unwind_user_calls_on_error()?;
                            return self.finish_uncaught(e);
                        }
                        if self.pending_ret.is_some() {
                            if let Some(result) = self.finish_pending_return(until_depth)? {
                                return Ok(result);
                            }
                            continue 'outer;
                        }
                        self.tick_budget();
                        if self.pending_timeout {
                            self.pending_timeout = false;
                            let e = self.timeout_failure();
                            if self.handle_or_promote_error(&e)? {
                                continue 'outer;
                            }
                            self.record_error_stack();
                            self.unwind_user_calls_on_error()?;
                            return self.finish_uncaught(e);
                        }
                        if self.pending_suspend || self.nested_user_call_suspended {
                            return self.take_task_suspend();
                        }
                        if self.pending_main_yield {
                            self.pending_main_yield = false;
                            if let Err(e) = self.scheduler_yield() {
                                if self.handle_or_promote_error(&e)? {
                                    continue 'outer;
                                }
                                self.record_error_stack();
                                self.unwind_user_calls_on_error()?;
                                return self.finish_uncaught(e);
                            }
                        }
                        if let Some(v) = self.pending_gen_yield.take() {
                            return Ok(InterpreterResult::Yielded(v));
                        }
                        let same_code = match (
                            lightweight_owner.as_ref(),
                            self.active_lightweight_func.as_ref(),
                        ) {
                            (Some(before), Some(after)) => Arc::ptr_eq(before, after),
                            (None, None) => {
                                let (before_ops, before_args) =
                                    module_hot.as_ref().expect("module hot owners");
                                Arc::ptr_eq(before_ops, &self.hot_ops)
                                    && Arc::ptr_eq(before_args, &self.hot_args)
                            }
                            _ => false,
                        };
                        if same_code {
                            continue 'hot;
                        }
                        continue 'outer;
                    }
                }
            }

            // pc 已越界（pc >= code_len）
            if until_depth.is_none() && self.user_call_frames.is_empty() {
                return Ok(InterpreterResult::Value(self.op_last_value()));
            }
            if until_depth.is_some_and(|d| self.user_call_frames.len() <= d) {
                return Ok(InterpreterResult::Value(self.op_last_value()));
            }
            if !self.user_call_frames.is_empty() {
                if let Some(ret) = self.complete_user_return_instruction(false, Value::None)? {
                    return Ok(InterpreterResult::Value(Some(ret)));
                }
                continue 'outer;
            }
            break;
        }
        Ok(InterpreterResult::Value(None))
    }

    /// 若已有脚本异常则分发；否则把**任意**宿主错误提升为语言异常再 `throw`。
    /// 返回 `true` 表示已跳到处理器，应继续执行。
    pub(super) fn handle_or_promote_error(&mut self, e: &RuntimeError) -> Result<bool> {
        if self.active_exception.is_some() {
            return self.dispatch_to_handler();
        }
        let message = e.message();
        // 已格式化的诊断 / 回溯不再二次提升。
        if message.starts_with("error:") || message.starts_with('\n') {
            return Ok(false);
        }
        let exc = exceptions::make_exception_kind(self, e.kind(), message)?;
        #[cfg(feature = "python")]
        if let Some(value) = e.foreign_value() {
            if exceptions::is_exception(self, value) {
                // Restore a round-tripped exception without cloning its instance
                // or replacing the traceback recorded at its original throw.
                self.active_exception = Some(value.clone());
                return self.dispatch_to_handler();
            }
            if let Value::Struct(instance) = &exc
                && instance.slots.borrow().len() > 2
            {
                instance.slots.borrow_mut()[2] = value.clone();
            }
        }
        match self.throw_value(exc) {
            Ok(()) => Ok(true),
            Err(_) => Ok(false),
        }
    }

    /// 未捕获脚本异常：保留 `kind` + 正文。人读 `TypeName: msg` 只在 traceback 末行拼一次。
    pub(super) fn host_error_from_active(&self) -> RuntimeError {
        let Some(exc) = self.active_exception.as_ref() else {
            return RuntimeError::msg(String::new());
        };
        let kind = exceptions::kind_of_value(exc).unwrap_or(crate::error::ExceptionKind::Runtime);
        let msg = exceptions::exception_message(exc).unwrap_or_default();
        RuntimeError::typed(kind, msg)
    }

    pub(super) fn finalize_runtime_error(&self, fallback: RuntimeError) -> RuntimeError {
        if self.active_exception.is_some() {
            self.host_error_from_active()
        } else {
            fallback
        }
    }

    pub(super) fn dispatch_to_handler(&mut self) -> Result<bool> {
        // 任务纤程内不得跳到宿主 try（否则 leave_scope 会卸掉 stop_* 以下的帧）。
        let stop_try = self
            .task_ctx
            .as_ref()
            .map_or(0, |c| c.stop_try)
            .max(self.sync_call_floors.last().map_or(0, |f| f.0))
            // 生成器内的异常必须先穿出生成器，由调用者的 try 处理；
            // 不能在生成器内直接跳到外层的 catch（那会跳过生成器帧清理）。
            .max(self.generator_run.last().map_or(0, |g| g.stop_try));
        if self.try_stack.len() <= stop_try {
            return Ok(false);
        }
        let Some(frame) = self.try_stack.last().cloned() else {
            return Ok(false);
        };
        let stop_ucf = self.task_ctx.as_ref().map_or(0, |c| c.stop_ucf);
        let stop_fast_ret = self.task_ctx.as_ref().map_or(0, |c| c.stop_fast_ret);
        // 先展开轻量 CallSelf，再展开完整用户调用帧，恢复 try 所在代码对象。
        let fast_floor = frame.fast_ret_sp.max(stop_fast_ret);
        self.pop_lightweight_frames_until(fast_floor);
        let ucf_floor = frame.user_call_depth.max(stop_ucf);
        self.pop_user_call_frames_until(ucf_floor);
        let stop_stack = self.task_ctx.as_ref().map_or(0, |c| c.stop_stack);
        let stop_iters = self.task_ctx.as_ref().map_or(0, |c| c.stop_iters);
        self.op_truncate(frame.stack_sp.max(stop_stack));
        self.iterators.truncate(frame.iterators_len.max(stop_iters));
        self.user_call_deferred = false;
        self.pending_ret = None;
        self.jump_to_pc(frame.catch_pc);
        Ok(true)
    }

    pub(crate) fn throw_value(&mut self, exc: Value) -> Result<()> {
        if !exceptions::is_exception(self, &exc) {
            return Err(RuntimeError::type_err("can only throw exception"));
        }
        // 重抛（尤其 `await` 失败任务）时保留首次抛出捕获的栈；
        // 否则任务内 `task` 帧会被主纤程几乎为空的帧列表替换掉。
        let tb = match traceback::get_exception_traceback(&exc) {
            Some(tb) if traceback::is_traceback(&tb) => tb,
            _ => traceback::capture_traceback(self),
        };
        let exc = traceback::set_exception_traceback(&exc, tb);
        self.active_exception = Some(exc.clone());
        if let Some(dbg) = &self.debug
            && dbg.borrow().exception_raised
        {
            let mut st = dbg.borrow_mut();
            st.request_break(crate::debug::StopReason::Breakpoint);
            crate::debug::mark_stopped(self, &mut st);
            self.debug_break_requested = true;
        }
        if self.dispatch_to_handler()? {
            return Ok(());
        }
        Err(self.host_error_from_active())
    }

    pub(super) fn decode_step_action(ins: &Instruction) -> StepAction {
        use Instruction as I;
        match ins {
            I::Push(v) => StepAction::Push(v.clone()),
            I::PushSmall(n) => StepAction::PushSmall(*n),
            I::Pop => StepAction::Pop,
            I::Add | I::AddNumNum | I::AddTextText | I::AddListList => StepAction::Add,
            I::Sub | I::SubNumNum => StepAction::Sub,
            I::Mul | I::MulNumNum => StepAction::Mul,
            I::Div | I::DivNumNum => StepAction::Div,
            I::Mod | I::ModNumNum => StepAction::Mod,
            I::Pow | I::PowNumNum => StepAction::Pow,
            I::BitAnd => StepAction::BitAnd,
            I::BitOr => StepAction::BitOr,
            I::BitXor => StepAction::BitXor,
            I::LShift => StepAction::LShift,
            I::RShift => StepAction::RShift,
            I::Neg => StepAction::Neg,
            I::Invert => StepAction::Invert,
            I::Not => StepAction::Not,
            I::TruthyNot => StepAction::TruthyNot,
            I::And => StepAction::And,
            I::Or => StepAction::Or,
            I::Eq | I::EqNumNum => StepAction::Eq,
            I::Ne | I::NeNumNum => StepAction::Ne,
            I::Lt | I::LtNumNum => StepAction::Lt,
            I::Le | I::LeNumNum => StepAction::Le,
            I::Gt | I::GtNumNum => StepAction::Gt,
            I::Ge | I::GeNumNum => StepAction::Ge,
            I::In => StepAction::In,
            I::Is => StepAction::Is,
            I::IsNot => StepAction::IsNot,
            I::Load(name) => StepAction::Load(name.clone()),
            I::LoadGlobal(idx) => StepAction::LoadGlobal(*idx),
            I::LoadMacro(name) => StepAction::LoadMacro(name.clone()),
            I::Store(name) => StepAction::Store(name.clone()),
            I::StoreGlobal(idx) => StepAction::StoreGlobal(*idx),
            I::NewVar { name, is_const } => StepAction::NewVar {
                name: name.clone(),
                is_const: *is_const,
            },
            I::NewVarOrLoad(name) => StepAction::NewVarOrLoad(name.clone()),
            I::LoadFast(slot) => StepAction::LoadFast(*slot),
            I::StoreFast(slot) => StepAction::StoreFast(*slot),
            I::LoadFastSubImm { slot, imm } => StepAction::LoadFastSubImm {
                slot: *slot,
                imm: *imm,
            },
            I::LoadFastLeImm { slot, imm } => StepAction::LoadFastLeImm {
                slot: *slot,
                imm: *imm,
            },
            I::LoadFastLtImm { slot, imm } => StepAction::LoadFastLtImm {
                slot: *slot,
                imm: *imm,
            },
            I::LoadFastGtImm { slot, imm } => StepAction::LoadFastGtImm {
                slot: *slot,
                imm: *imm,
            },
            I::LoadFastEqImm { slot, imm } => StepAction::LoadFastEqImm {
                slot: *slot,
                imm: *imm,
            },
            I::LoadFastAddImmStore { slot, imm } => StepAction::LoadFastAddImmStore {
                slot: *slot,
                imm: *imm,
            },
            I::LoadFastAddStore { dst, src } => StepAction::LoadFastAddStore {
                dst: *dst,
                src: *src,
            },
            I::LoadFastSqrGt { sqr_slot, rhs_slot } => StepAction::LoadFastSqrGt {
                sqr_slot: *sqr_slot,
                rhs_slot: *rhs_slot,
            },
            I::LoadFastModEq0 { lhs_slot, rhs_slot } => StepAction::LoadFastModEq0 {
                lhs_slot: *lhs_slot,
                rhs_slot: *rhs_slot,
            },
            I::BindFast {
                slot,
                name,
                is_const,
            } => StepAction::BindFast {
                slot: *slot,
                name: name.clone(),
                is_const: *is_const,
            },
            I::EnterScope => StepAction::EnterScope,
            I::LeaveScope => StepAction::LeaveScope,
            I::Label(_) => StepAction::Label,
            I::Goto(target) => StepAction::Goto(*target),
            I::GotoIf(target) => StepAction::GotoIf(*target),
            I::GotoIfNot(target) => StepAction::GotoIfNot(*target),
            I::LoopCountdown(target) => StepAction::LoopCountdown(*target),
            I::Call { argc } => StepAction::Call { argc: *argc },
            I::CallGlobal { global_idx, argc } => StepAction::CallGlobal {
                global_idx: *global_idx,
                argc: *argc,
            },
            I::CallSelf { argc } => StepAction::CallSelf { argc: *argc },
            I::CallList => StepAction::CallList,
            I::CallEx => StepAction::CallEx,
            I::MacroCall { argc } => StepAction::MacroCall { argc: *argc },
            I::ListAppend => StepAction::ListAppend,
            I::ListExtend => StepAction::ListExtend,
            I::DictSet => StepAction::DictSet,
            I::SetAdd => StepAction::SetAdd,
            I::Ret => StepAction::Ret,
            I::RetFast(slot) => StepAction::RetFast(*slot),
            I::RetLeave => StepAction::RetLeave,
            I::VecNew(n) => StepAction::VecNew(*n),
            I::DictNew(n) => StepAction::DictNew(*n),
            I::SetNew(n) => StepAction::SetNew(*n),
            I::TupleNew(n) => StepAction::TupleNew(*n),
            I::Index => StepAction::Index,
            I::IndexSet => StepAction::IndexSet,
            I::SliceGet => StepAction::SliceGet,
            I::SliceSet => StepAction::SliceSet,
            I::DelIndex => StepAction::DelIndex,
            I::DelName(name) => StepAction::DelName(name.clone()),
            I::DelAttr(field) => StepAction::DelAttr(field.clone()),
            I::GetAttr(field) => StepAction::GetAttr(field.clone()),
            I::StructNew { name, argc } => StepAction::StructNew {
                name: name.clone(),
                argc: *argc,
            },
            I::VariantNew { name } => StepAction::VariantNew { name: name.clone() },
            I::SetField(field) => StepAction::SetField(field.clone()),
            I::IterNew => StepAction::IterNew,
            I::IterNext => StepAction::IterNext,
            I::IterEnd => StepAction::IterEnd,
            I::Throw => StepAction::Throw,
            I::PushExc => StepAction::PushExc,
            I::EnterTry {
                catch_label,
                else_label,
                end_label,
            } => StepAction::EnterTry {
                catch_label: *catch_label,
                else_label: *else_label,
                end_label: *end_label,
            },
            I::EndTry => StepAction::EndTry,
            I::PopTry => StepAction::PopTry,
            I::ExcMatch(type_name) => StepAction::ExcMatch(type_name.clone()),
            I::IsList => StepAction::IsList,
            I::ListLen => StepAction::ListLen,
            I::IsInstance(type_name) => StepAction::IsInstance(type_name.clone()),
            I::MatchEq => StepAction::MatchEq,
            I::UnpackExact(n) => StepAction::UnpackExact(*n),
            I::UnpackRest { before, after } => StepAction::UnpackRest {
                before: *before,
                after: *after,
            },
            I::Rethrow => StepAction::Rethrow,
            I::TypeCheck => StepAction::TypeCheck,
            I::ResolveFuncTypes => StepAction::ResolveFuncTypes,
            I::FindMod(parts) => StepAction::FindMod(parts.clone()),
            I::FindModFile(path) => StepAction::FindModFile(path.clone()),
            I::RegisterExport(name) => StepAction::RegisterExport(name.clone()),
            I::GoCall(argc) => StepAction::GoCall { argc: *argc },
            I::GoCallEx => StepAction::GoCallEx,
            I::GoValue => StepAction::GoValue,
            I::Await => StepAction::Await,
            I::Suspend => StepAction::Suspend,
            I::Yield => StepAction::Yield,
            I::YieldFrom => StepAction::YieldFrom,
            I::SelectTryRecv => StepAction::SelectTryRecv,
            I::SelectTrySend => StepAction::SelectTrySend,
            I::SelectPollTask => StepAction::SelectPollTask,
            I::MakeDeadline => StepAction::MakeDeadline,
            I::SelectPollDeadline => StepAction::SelectPollDeadline,
            I::SelectIdle(n) => StepAction::SelectIdle(*n),
            I::SelectBegin(n) => StepAction::SelectBegin(*n),
            I::SelectNextIndex => StepAction::SelectNextIndex,
        }
    }

    #[inline(always)]
    pub(super) fn current_code(&self) -> &[Instruction] {
        self.active_lightweight_func
            .as_ref()
            .map_or(self.code.as_slice(), |func| func.body.as_slice())
    }

    #[inline(always)]
    pub(super) fn current_line_map(&self) -> &[usize] {
        self.active_lightweight_func
            .as_ref()
            .map_or(self.active_line_map.as_slice(), |func| {
                func.line_map.as_slice()
            })
    }

    #[inline(always)]
    pub(super) fn current_column_map(&self) -> &[usize] {
        self.active_lightweight_func
            .as_ref()
            .map_or(self.active_column_map.as_slice(), |func| {
                func.column_map.as_slice()
            })
    }

    pub(super) fn step(&mut self) -> Result<()> {
        let pc = self.pc;
        let code_len = self.current_code().len();
        if pc >= code_len {
            return Err(RuntimeError::msg(format!(
                "internal: pc {pc} out of range (code len {})",
                code_len
            )));
        }
        self.pc += 1;
        let action = Self::decode_step_action(&self.current_code()[pc]);
        self.run_step_action(action)
    }

    /// 指令内嵌常量：随程序字节码存活，不进入 GC 跟踪表。
    /// 若跟踪，由于 GC 根集不遍历指令流，常量容器（list/dict 等）会被
    /// 误判为不可达并清空内部（quote 的占位符列表即由此丢失）。
    #[inline]
    pub(super) fn push_constant(&mut self, v: Value) {
        self.op_push(StackVal::from_value(v));
        self.maybe_auto_gc();
    }

    pub(super) fn run_step_action(&mut self, action: StepAction) -> Result<()> {
        match action {
            StepAction::Push(v) => self.push_constant(v),
            StepAction::PushSmall(n) => self.push_int(n),
            StepAction::Pop => {
                if self.stack_sp == 0 {
                    return Err(RuntimeError::msg("internal: stack underflow (Pop)"));
                }
                self.op_pop();
            }
            StepAction::Add => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = match (&a, &b) {
                    (Value::Num(Num::Small(x)), Value::Num(Num::Small(y))) => {
                        Value::Num(x.checked_add(*y).map_or_else(
                            || {
                                Num::from_bigint(
                                    num_bigint::BigInt::from(*x) + num_bigint::BigInt::from(*y),
                                )
                            },
                            Num::Small,
                        ))
                    }
                    (Value::Num(_), Value::Num(_)) => a.add(&b)?,
                    _ => {
                        self.dispatch_binary_arith(&a, &b, "__add__", "__radd__", |x, y| x.add(y))?
                    }
                };
                self.push_value(result);
            }
            StepAction::Sub => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = match (&a, &b) {
                    (Value::Num(Num::Small(x)), Value::Num(Num::Small(y))) => {
                        Value::Num(x.checked_sub(*y).map_or_else(
                            || {
                                Num::from_bigint(
                                    num_bigint::BigInt::from(*x) - num_bigint::BigInt::from(*y),
                                )
                            },
                            Num::Small,
                        ))
                    }
                    (Value::Num(_), Value::Num(_)) => a.sub(&b)?,
                    _ => {
                        self.dispatch_binary_arith(&a, &b, "__sub__", "__rsub__", |x, y| x.sub(y))?
                    }
                };
                self.push_value(result);
            }
            StepAction::Mul => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = if matches!((&a, &b), (Value::Num(_), Value::Num(_))) {
                    a.mul(&b)?
                } else {
                    self.dispatch_binary_arith(&a, &b, "__mul__", "__rmul__", |x, y| x.mul(y))?
                };
                self.push_value(result);
            }
            StepAction::Div => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = if matches!((&a, &b), (Value::Num(_), Value::Num(_))) {
                    a.div(&b)?
                } else {
                    self.dispatch_binary_arith(&a, &b, "__div__", "__rdiv__", |x, y| x.div(y))?
                };
                self.push_value(result);
            }
            StepAction::Pow => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = if matches!((&a, &b), (Value::Num(_), Value::Num(_))) {
                    a.pow(&b)?
                } else {
                    self.dispatch_binary_arith(&a, &b, "__pow__", "__rpow__", |x, y| x.pow(y))?
                };
                self.push_value(result);
            }
            StepAction::Mod => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = if matches!((&a, &b), (Value::Num(_), Value::Num(_))) {
                    a.rem(&b)?
                } else {
                    self.dispatch_binary_arith(&a, &b, "__mod__", "__rmod__", |x, y| x.rem(y))?
                };
                self.push_value(result);
            }
            StepAction::BitAnd => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = if matches!((&a, &b), (Value::Num(_), Value::Num(_))) {
                    a.bitand(&b)?
                } else {
                    self.dispatch_binary_arith(&a, &b, "__and__", "__rand__", |x, y| x.bitand(y))?
                };
                self.push_value(result);
            }
            StepAction::BitOr => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = if matches!((&a, &b), (Value::Num(_), Value::Num(_))) {
                    a.bitor(&b)?
                } else {
                    self.dispatch_binary_arith(&a, &b, "__or__", "__ror__", |x, y| x.bitor(y))?
                };
                self.push_value(result);
            }
            StepAction::BitXor => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = if matches!((&a, &b), (Value::Num(_), Value::Num(_))) {
                    a.bitxor(&b)?
                } else {
                    self.dispatch_binary_arith(&a, &b, "__xor__", "__rxor__", |x, y| x.bitxor(y))?
                };
                self.push_value(result);
            }
            StepAction::LShift => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = if matches!((&a, &b), (Value::Num(_), Value::Num(_))) {
                    a.lshift(&b)?
                } else {
                    self.dispatch_binary_arith(&a, &b, "__lshift__", "__rlshift__", |x, y| {
                        x.lshift(y)
                    })?
                };
                self.push_value(result);
            }
            StepAction::RShift => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = if matches!((&a, &b), (Value::Num(_), Value::Num(_))) {
                    a.rshift(&b)?
                } else {
                    self.dispatch_binary_arith(&a, &b, "__rshift__", "__rrshift__", |x, y| {
                        x.rshift(y)
                    })?
                };
                self.push_value(result);
            }
            StepAction::Neg => {
                let a = self.pop()?;
                let result = self.dispatch_neg(&a)?;
                self.push_value(result);
            }
            StepAction::Invert => {
                let a = self.pop()?;
                let result = self.dispatch_invert(&a)?;
                self.push_value(result);
            }
            StepAction::Not => {
                let a = self.pop()?;
                match a {
                    Value::Bool(b) => self.push_bool(!b),
                    _ => return Err(RuntimeError::type_err("! requires bool")),
                }
            }
            StepAction::TruthyNot => {
                let a = self.pop()?;
                let t = self.value_is_truthy(&a)?;
                self.push_bool(!t);
            }
            StepAction::And | StepAction::Or => {
                return Err(RuntimeError::type_err(
                    "internal: And/Or opcodes must be lowered to jumps by codegen",
                ));
            }
            StepAction::Eq => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = self.dispatch_eq(&a, &b)?;
                self.push_bool(result);
            }
            StepAction::Ne => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = self.dispatch_ne(&a, &b)?;
                self.push_bool(result);
            }
            StepAction::Lt => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = match compare_values(&a, &b) {
                    Ok(ord) => ord == std::cmp::Ordering::Less,
                    Err(_) => self.dispatch_compare(&a, &b, "__lt__", |x, y| {
                        Ok(compare_values(x, y)? == std::cmp::Ordering::Less)
                    })?,
                };
                self.push_bool(result);
            }
            StepAction::Le => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = match compare_values(&a, &b) {
                    Ok(ord) => ord != std::cmp::Ordering::Greater,
                    Err(_) => self.dispatch_compare(&a, &b, "__le__", |x, y| {
                        Ok(compare_values(x, y)? != std::cmp::Ordering::Greater)
                    })?,
                };
                self.push_bool(result);
            }
            StepAction::Gt => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = match compare_values(&a, &b) {
                    Ok(ord) => ord == std::cmp::Ordering::Greater,
                    Err(_) => self.dispatch_compare(&a, &b, "__gt__", |x, y| {
                        Ok(compare_values(x, y)? == std::cmp::Ordering::Greater)
                    })?,
                };
                self.push_bool(result);
            }
            StepAction::Ge => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = match compare_values(&a, &b) {
                    Ok(ord) => ord != std::cmp::Ordering::Less,
                    Err(_) => self.dispatch_compare(&a, &b, "__ge__", |x, y| {
                        Ok(compare_values(x, y)? != std::cmp::Ordering::Less)
                    })?,
                };
                self.push_bool(result);
            }
            StepAction::In => {
                let container = self.pop()?;
                let item = self.pop()?;
                let is_member = self.value_contains(&container, &item)?;
                self.push_bool(is_member);
            }
            StepAction::Is => {
                let b = self.pop()?;
                let a = self.pop()?;
                self.push_bool(values_identical(&a, &b));
            }
            StepAction::IsNot => {
                let b = self.pop()?;
                let a = self.pop()?;
                self.push_bool(!values_identical(&a, &b));
            }
            StepAction::ListAppend => {
                let val = self.pop()?;
                let list = self.pop()?;
                match list {
                    Value::List(l) => {
                        self.check_list_element_write(&l, &val)?;
                        {
                            let mut items = l.borrow_mut();
                            // 推导式首个元素到来时按迭代器长度提示预留容量，
                            // 避免 50k 级别 ListAppend 的反复 realloc/copy。
                            if items.is_empty()
                                && items.capacity() == 0
                                && let Some(hint) = self
                                    .iterators
                                    .last()
                                    .and_then(|it| iterator_len_hint(&it.state.borrow().kind))
                            {
                                items.reserve(hint.min(1 << 20));
                            }
                            items.push(val);
                        }
                        self.op_push(StackVal::from_value(Value::List(l)));
                    }
                    _ => return Err(RuntimeError::type_err("ListAppend requires list")),
                }
            }
            StepAction::ListExtend => {
                let rhs = self.pop()?;
                let lhs = self.pop()?;
                match (lhs, rhs) {
                    (Value::List(l), Value::List(r)) => {
                        let items: Vec<_> = r.borrow().iter().cloned().collect();
                        for item in &items {
                            self.check_list_element_write(&l, item)?;
                        }
                        l.borrow_mut().extend(items);
                        self.op_push(StackVal::from_value(Value::List(l)));
                    }
                    _ => return Err(RuntimeError::type_err("ListExtend requires lists")),
                }
            }
            StepAction::DictSet => {
                let val = self.pop()?;
                let key = self.pop()?;
                let dict = self.pop()?;
                match dict {
                    Value::Dict(d) => {
                        self.check_dict_write(&d, &key, &val)?;
                        let vk = ValueKey::from_value(&key)?;
                        d.borrow_mut().insert(vk, val);
                        self.op_push(StackVal::from_value(Value::Dict(d)));
                    }
                    _ => return Err(RuntimeError::type_err("DictSet requires dict")),
                }
            }
            StepAction::SetAdd => {
                let val = self.pop()?;
                let set = self.pop()?;
                match set {
                    Value::Set(s) => {
                        self.check_set_element_write(&s, &val)?;
                        let vk = ValueKey::from_value(&val)?;
                        s.borrow_mut().insert(vk);
                        self.op_push(StackVal::from_value(Value::Set(s)));
                    }
                    _ => return Err(RuntimeError::type_err("SetAdd requires set")),
                }
            }
            StepAction::Load(name) => {
                self.push_value(self.load_name(&name)?);
            }
            StepAction::LoadGlobal(idx) => {
                self.push_value(self.load_script_global(idx)?);
            }
            StepAction::LoadMacro(name) => {
                self.push_value(self.load_macro(&name)?);
            }
            StepAction::Store(name) => {
                let val = self.pop()?;
                self.store_name(&name, val)?;
            }
            StepAction::StoreGlobal(idx) => {
                let val = self.pop()?;
                self.exec_store_global(idx, val)?;
            }
            StepAction::NewVar { name, is_const } => {
                if self.locals_stack.is_empty() {
                    // `NewVar` 是一次新的绑定声明。顶层循环体没有独立的
                    // 词法帧，同一条 `let` 会在每次迭代重新执行；若不清除
                    // 上一次迭代 finalize 留下的封印，第二次迭代的初始化
                    // store 会被误判成「给 const 赋值」。
                    self.const_names.remove(name.as_str());
                    self.has_const_names = !self.const_names.is_empty();
                    if is_const {
                        self.has_pending_const = true;
                        self.pending_const.insert(name.clone());
                    }
                    if !self.globals.contains_key(name.as_str()) {
                        self.globals.insert(name, Value::None);
                    }
                } else {
                    let frame = self.locals_stack.len() - 1;
                    // New lexical names append after the frame's existing slots.
                    let next_slot = self.locals_stack[frame].len();
                    let names = self.scope_name_map_mut(frame);
                    if !names.contains_key(name.as_str()) {
                        let slot = next_slot;
                        names.insert(name.clone(), slot);
                        if is_const {
                            self.local_consts[frame].pending_slots.insert(slot);
                        }
                        if self.locals_stack[frame].len() <= slot {
                            self.locals_stack[frame].resize(slot + 1, Value::None);
                        }
                    }
                }
            }
            StepAction::NewVarOrLoad(name) => {
                if !self.globals.contains_key(name.as_str()) {
                    self.globals.insert(name.clone(), Value::None);
                }
                self.push_value(self.load_name(&name)?);
            }
            StepAction::EnterScope => {
                self.locals_stack.push(Vec::new());
                self.name_to_slot.push(None);
                self.local_consts.push(LocalConstState::default());
            }
            StepAction::LeaveScope => {
                if let Some(frame) = self.locals_stack.pop() {
                    self.recycle_local_frame(frame);
                }
                self.name_to_slot.pop();
                self.local_consts.pop();
            }
            StepAction::BindFast {
                slot,
                name,
                is_const,
            } => {
                let val = self
                    .pop()
                    .map_err(|_| RuntimeError::msg("internal: BindFast with empty stack"))?;
                self.local_set(slot, val);
                if let Some(frame) = self.locals_stack.len().checked_sub(1) {
                    let names = self.scope_name_map_mut(frame);
                    names.insert(name.clone(), slot);
                    if is_const {
                        self.local_consts[frame].const_slots.insert(slot);
                    }
                }
            }
            StepAction::LoadFast(slot) => {
                self.op_push(self.load_fast_sv(slot));
            }
            StepAction::StoreFast(slot) => {
                self.reject_const_fast_store(slot)?;
                let val = self.pop()?;
                let cell = self.locals_stack.last().and_then(|frame| {
                    frame.get(slot).and_then(|v| match v {
                        Value::Cell(c) => Some(c.clone()),
                        _ => None,
                    })
                });
                if let Some(cell) = cell {
                    *cell.borrow_mut() = val;
                } else {
                    self.local_set(slot, val);
                }
            }
            StepAction::LoadFastSubImm { slot, imm } => {
                let sv = self.load_fast_sv(slot);
                self.op_push(sv);
                self.op_push_int(imm);
                let b = self.op_pop();
                let a = self.op_pop();
                self.exec_sub_slow(a, b)?;
            }
            StepAction::LoadFastLeImm { slot, imm } => {
                self.push_fast_cmp_imm(slot, imm, "__le__", |c| {
                    c == std::cmp::Ordering::Less || c == std::cmp::Ordering::Equal
                })?;
            }
            StepAction::LoadFastLtImm { slot, imm } => {
                self.push_fast_cmp_imm(slot, imm, "__lt__", |c| c == std::cmp::Ordering::Less)?;
            }
            StepAction::LoadFastGtImm { slot, imm } => {
                self.push_fast_cmp_imm(slot, imm, "__gt__", |c| c == std::cmp::Ordering::Greater)?;
            }
            StepAction::LoadFastEqImm { slot, imm } => {
                self.push_fast_cmp_imm(slot, imm, "__eq__", |c| c == std::cmp::Ordering::Equal)?;
            }
            StepAction::LoadFastAddImmStore { slot, imm } => {
                self.reject_const_fast_store(slot)?;
                let sv = self.load_fast_sv(slot);
                self.op_push(sv);
                self.op_push_int(imm);
                let b = self.op_pop();
                let a = self.op_pop();
                self.exec_add_slow(a, b)?;
                let v = self.pop_hot();
                self.store_fast_sv(slot, v);
            }
            StepAction::LoadFastAddStore { dst, src } => {
                self.reject_const_fast_store(dst)?;
                let a = self.load_fast_sv(dst);
                let b = self.load_fast_sv(src);
                self.op_push(a);
                self.op_push(b);
                let rhs = self.op_pop();
                let lhs = self.op_pop();
                self.exec_add_slow(lhs, rhs)?;
                let v = self.pop_hot();
                self.store_fast_sv(dst, v);
            }
            StepAction::LoadFastSqrGt { sqr_slot, rhs_slot } => {
                let d = self.load_fast_sv(sqr_slot);
                self.op_push(d.copy_imm());
                self.op_push(d);
                self.exec_mul_num()?;
                let n = self.load_fast_sv(rhs_slot);
                self.op_push(n);
                self.exec_cmp_num("__gt__", |c| c == std::cmp::Ordering::Greater)?;
            }
            StepAction::LoadFastModEq0 { lhs_slot, rhs_slot } => {
                let a = self.load_fast_sv(lhs_slot);
                let b = self.load_fast_sv(rhs_slot);
                self.op_push(a);
                self.op_push(b);
                self.exec_mod_num()?;
                self.op_push_int(0);
                let z = self.pop_hot();
                let r = self.pop_hot();
                let eq = match (&r, &z) {
                    (StackVal::Int(x), StackVal::Int(y)) => x == y,
                    _ => {
                        let av = r.to_value();
                        let bv = z.to_value();
                        self.dispatch_eq(&av, &bv)?
                    }
                };
                self.op_push_bool(eq);
            }
            StepAction::Label => {}
            StepAction::Goto(target) => {
                self.jump_or_halt(target)?;
            }
            StepAction::GotoIf(target) => {
                let cond = self.pop()?;
                if self.value_is_truthy_fast(&cond)? {
                    self.jump_or_halt(target)?;
                }
            }
            StepAction::GotoIfNot(target) => {
                let cond = self.pop()?;
                if !self.value_is_truthy_fast(&cond)? {
                    self.jump_or_halt(target)?;
                }
            }
            StepAction::LoopCountdown(target) => {
                let counter = self.pop()?;
                match counter {
                    Value::Num(n) => {
                        if n.cmp_num(&Num::Small(0)) == std::cmp::Ordering::Greater {
                            // 复用减法慢路径以正确处理 BigInt / 溢出提升。
                            self.op_push(StackVal::from_value(Value::Num(n)));
                            self.op_push_int(1);
                            let b = self.pop_hot();
                            let a = self.pop_hot();
                            self.exec_sub_slow(a, b)?;
                        } else {
                            self.jump_or_halt(target)?;
                        }
                    }
                    other => {
                        return Err(RuntimeError::type_err(format!(
                            "loop count must be a number, got {}",
                            other.type_name()
                        )));
                    }
                }
            }
            StepAction::Call { argc } => {
                let callee = self.pop_sv()?.into_value();
                self.call_args_buf.clear();
                for _ in 0..argc {
                    let arg = self.pop()?;
                    self.call_args_buf.push(arg);
                }
                self.call_args_buf.reverse();
                let args = std::mem::take(&mut self.call_args_buf);
                let result = self.call_value(callee, args)?;
                self.finish_value_call(result)?;
            }
            StepAction::CallGlobal { global_idx, argc } => {
                let callee = self.load_script_global(global_idx)?;
                self.call_args_buf.clear();
                for _ in 0..argc {
                    let arg = self.pop()?;
                    self.call_args_buf.push(arg);
                }
                self.call_args_buf.reverse();
                let args = std::mem::take(&mut self.call_args_buf);
                let result = self.call_value(callee, args)?;
                self.finish_value_call(result)?;
            }
            StepAction::CallSelf { argc } => {
                let func = self
                    .func_stack
                    .last()
                    .cloned()
                    .ok_or_else(|| RuntimeError::msg("CallSelf outside function"))?;
                if func.lightweight() && !self.debug_active {
                    self.call_self_lightweight(argc, func.entry_pc, func.frame_slots);
                    self.take_hot_failure()?;
                } else {
                    self.call_args_buf.clear();
                    for _ in 0..argc {
                        let arg = self.pop()?;
                        self.call_args_buf.push(arg);
                    }
                    self.call_args_buf.reverse();
                    let args = std::mem::take(&mut self.call_args_buf);
                    let bound = self.bind_call_arguments(&func, args, DictMap::new())?;
                    if func.is_generator() {
                        // 自递归生成器调用与其他调用点一致：创建惰性迭代器，
                        // 不能按普通函数同步执行其 body（会破坏外层生成器状态）。
                        let iter = self.make_generator_iterator(func, bound)?;
                        self.finish_value_call(iter)?;
                    } else {
                        self.setup_user_call(func, bound, true)?;
                        self.user_call_deferred = true;
                    }
                }
            }
            StepAction::CallList => {
                let callee = self.pop()?;
                let arglist = self.pop()?;
                let args = match arglist {
                    Value::List(l) => l.borrow().clone(),
                    _ => return Err(RuntimeError::type_err("CallList requires arg list")),
                };
                let result = self.call_value(callee, args)?;
                self.finish_value_call(result)?;
            }
            StepAction::CallEx => {
                let callee = self.pop()?;
                let kwargs_v = self.pop()?;
                let arglist = self.pop()?;
                let positional = match arglist {
                    Value::List(l) => l.borrow().clone(),
                    _ => return Err(RuntimeError::type_err("CallEx requires arg list")),
                };
                let kwargs = match kwargs_v {
                    Value::Dict(d) => d.borrow().clone(),
                    _ => return Err(RuntimeError::type_err("CallEx requires kwargs dict")),
                };
                let result = self.call_value_ex(callee, positional, kwargs)?;
                self.finish_value_call(result)?;
            }
            StepAction::MacroCall { argc } => {
                let callee = self.pop()?;
                let mut args = Vec::new();
                for _ in 0..argc {
                    args.push(self.pop()?);
                }
                args.reverse();
                let result = match callee {
                    Value::Macro(m) => self.call_macro(m, args)?,
                    Value::Function(_) => {
                        return Err(RuntimeError::msg(
                            "function cannot be invoked with {}; use () syntax",
                        ));
                    }
                    other => {
                        return Err(RuntimeError::type_err(format!(
                            "macro call requires macro value, got {}",
                            other.type_name()
                        )));
                    }
                };
                if self.active_exception.is_none() {
                    self.push_value(result);
                }
            }
            StepAction::Ret => {
                if let Some(ret_pc) = self.pop_fast_ret() {
                    self.pop_lightweight_frame();
                    self.pc = ret_pc;
                } else {
                    let result_sv = if self.stack_sp == 0 {
                        StackVal::Empty
                    } else {
                        self.op_pop()
                    };
                    self.pending_ret = Some((false, result_sv));
                    self.pc = self.code.len();
                }
            }
            StepAction::RetFast(slot) => {
                if let Some(ret_pc) = self.pop_fast_ret() {
                    self.finish_lightweight_fast_return(slot, ret_pc, None);
                } else {
                    let result_sv = self.load_fast_sv(slot);
                    self.pending_ret = Some((false, result_sv));
                    self.pc = self.code.len();
                }
            }
            StepAction::RetLeave => {
                if let Some(ret_pc) = self.pop_fast_ret() {
                    self.pop_lightweight_frame();
                    self.pc = ret_pc;
                } else {
                    let result_sv = if self.stack_sp == 0 {
                        StackVal::Empty
                    } else {
                        self.op_pop()
                    };
                    self.pending_ret = Some((true, result_sv));
                    self.pc = self.code.len();
                }
            }
            StepAction::VecNew(n) => {
                let mut elems = Vec::new();
                for _ in 0..n {
                    elems.push(self.pop()?);
                }
                elems.reverse();
                let val = Value::List(Shared::new(elems));
                self.track_value(&val);
                self.push_value(val);
            }
            StepAction::DictNew(n) => {
                // 栈顶是最后一对 `(k, v)`；从栈顶弹出得到的是反序。
                // 必须恢复正序再 `insert`，否则字面量里靠前的重复键会覆盖靠后的键。
                let mut pairs: Vec<(ValueKey, Value)> = Vec::with_capacity(n);
                for _ in 0..n {
                    let v = self.pop()?;
                    let k = self.pop()?;
                    pairs.push((ValueKey::from_value(&k)?, v));
                }
                let mut map = crate::value::DictMap::new();
                for (k, v) in pairs.into_iter().rev() {
                    map.insert(k, v);
                }
                let val = Value::Dict(Shared::new(map));
                self.track_value(&val);
                self.push_value(val);
            }
            StepAction::SetNew(n) => {
                let mut elems = Vec::with_capacity(n);
                for _ in 0..n {
                    elems.push(self.pop()?);
                }
                elems.reverse();
                let mut set = crate::value::SetMap::new();
                for v in elems {
                    set.insert(ValueKey::from_value(&v)?);
                }
                let val = Value::Set(Shared::new(set));
                self.track_value(&val);
                self.push_value(val);
            }
            StepAction::TupleNew(n) => {
                let mut elems = Vec::with_capacity(n);
                for _ in 0..n {
                    elems.push(self.pop()?);
                }
                elems.reverse();
                self.push_value(Value::Tuple(elems.into()));
            }
            StepAction::Index => {
                let idx = self.pop()?;
                let obj = self.pop()?;
                let result = index_value(self, &obj, &idx)?;
                self.push_value(result);
            }
            StepAction::IndexSet => {
                let val = self.pop()?;
                let idx = self.pop()?;
                let obj = self.pop()?;
                // 与 Store 一致：赋值语句不向操作数栈压返回值，否则会污染外层已压栈实参。
                index_set(self, &obj, &idx, val)?;
            }
            StepAction::SliceGet => {
                let step = self.pop()?;
                let end = self.pop()?;
                let start = self.pop()?;
                let obj = self.pop()?;
                let result = slice_get(self, &obj, &start, &end, &step)?;
                self.push_value(result);
            }
            StepAction::SliceSet => {
                let val = self.pop()?;
                let step = self.pop()?;
                let end = self.pop()?;
                let start = self.pop()?;
                let obj = self.pop()?;
                slice_set(self, &obj, &start, &end, &step, val)?;
            }
            StepAction::DelIndex => {
                let idx = self.pop()?;
                let obj = self.pop()?;
                del_index(self, &obj, &idx)?;
            }
            StepAction::DelName(name) => {
                self.delete_name(&name)?;
            }
            StepAction::DelAttr(field) => {
                let obj = self.pop()?;
                del_attr(self, &obj, &field)?;
            }
            StepAction::GetAttr(field) => {
                let obj = self.pop()?;
                let val = get_attr(self, &obj, &field)?;
                self.push_value(val);
            }
            StepAction::StructNew { name, argc } => {
                let mut args = Vec::new();
                for _ in 0..argc {
                    args.push(self.pop()?);
                }
                args.reverse();
                let val = make_struct(self, &name, args, None, DictMap::new())?;
                self.push_value(val);
            }
            StepAction::VariantNew { name } => {
                let payload = self.pop()?;
                let val = wrap_variant_payload(self, &name, None, payload)?;
                self.push_value(val);
            }
            StepAction::SetField(field) => {
                let val = self.pop()?;
                let obj = self.pop()?;
                set_field(self, &obj, &field, val)?;
            }
            StepAction::IterNew => {
                let obj = self.pop()?;
                let rc = self.to_iterator_shared(&obj)?;
                self.gc.track_iter(&rc);
                self.iterators.push(ActiveIter { state: rc });
            }
            StepAction::IterNext => {
                let active = self
                    .iterators
                    .last()
                    .ok_or_else(|| RuntimeError::msg("no iterator"))?;
                // Integer range 是 for 循环最常见的形态；直接推进共享游标，
                // 省去每轮的 Arc clone 与完整的迭代器协议分发。
                let range_next = {
                    let mut borrowed = active.state.borrow_mut();
                    if let IteratorKind::Range {
                        current,
                        stop,
                        step,
                    } = &mut borrowed.kind
                    {
                        if (*step > 0 && *current >= *stop) || (*step < 0 && *current <= *stop) {
                            Some(None)
                        } else {
                            let value = *current;
                            *current = current.checked_add(*step).unwrap_or(*stop);
                            Some(Some(value))
                        }
                    } else {
                        None
                    }
                };
                if let Some(next) = range_next {
                    if let Some(value) = next {
                        self.push_value(Value::Num(Num::Small(value)));
                        self.push_bool(true);
                    } else {
                        self.push_bool(false);
                    }
                } else {
                    let state = active.state.clone();
                    match self.advance_iterator(&state) {
                        Ok(Some(val)) => {
                            // Channel.recv 等在任务内阻塞：挂起并重试 IterNext，勿把哨兵 none 当元素。
                            if self.block_suspend {
                                self.block_suspend = false;
                                if self.pc > 0 {
                                    self.pc -= 1;
                                }
                                self.pending_suspend = true;
                                return Ok(());
                            }
                            self.push_value(val);
                            self.push_bool(true);
                        }
                        Ok(None) => {
                            if self.block_suspend {
                                self.block_suspend = false;
                                if self.pc > 0 {
                                    self.pc -= 1;
                                }
                                self.pending_suspend = true;
                                return Ok(());
                            }
                            self.push_bool(false);
                        }
                        Err(e) => {
                            if e.kind() == crate::error::ExceptionKind::StopIteration {
                                self.push_bool(false);
                                return Ok(());
                            }
                            return Err(e);
                        }
                    }
                }
            }
            StepAction::IterEnd => {
                self.iterators.pop();
            }
            StepAction::Throw => {
                let exc = self.pop()?;
                return self.throw_value(exc);
            }
            StepAction::EnterTry {
                catch_label,
                else_label,
                end_label,
            } => {
                self.try_stack.push(TryFrame {
                    catch_pc: catch_label,
                    else_pc: else_label,
                    end_pc: end_label,
                    user_call_depth: self.user_call_frames.len(),
                    stack_sp: self.stack_sp,
                    iterators_len: self.iterators.len(),
                    fast_ret_sp: self.fast_ret_sp,
                });
            }
            StepAction::EndTry => {
                // 成功离开 try：先弹出帧，再跳到 else / end。
                // 这样 else 与成功清理不再被同一 handler 覆盖。
                let frame = self
                    .try_stack
                    .pop()
                    .ok_or_else(|| RuntimeError::msg("END_TRY without ENTER_TRY"))?;
                let target = if frame.else_pc != 0 {
                    frame.else_pc
                } else {
                    frame.end_pc
                };
                self.jump_to_pc(target);
            }
            StepAction::PopTry => {
                self.try_stack.pop();
                self.active_exception = None;
            }
            StepAction::PushExc => {
                let exc = self
                    .active_exception
                    .clone()
                    .ok_or_else(|| RuntimeError::msg("no active exception"))?;
                self.push_value(exc);
            }
            StepAction::ExcMatch(type_name) => {
                let matched = self
                    .active_exception
                    .as_ref()
                    .is_some_and(|e| exceptions::struct_is_a(self, e, &type_name));
                self.push_bool(matched);
            }
            StepAction::IsList => {
                let v = self.pop()?;
                let is_list = match &v {
                    Value::List(_) | Value::Tuple(_) => true,
                    Value::Frozen(f) => matches!(f.as_ref(), FrozenValue::List(_)),
                    _ => false,
                };
                self.push_bool(is_list);
            }
            StepAction::ListLen => {
                let v = self.pop()?;
                let n = match &v {
                    Value::List(lst) => lst.borrow().len(),
                    Value::Tuple(t) => t.len(),
                    Value::Frozen(f) => match f.as_ref() {
                        FrozenValue::List(items) => items.len(),
                        _ => return Err(RuntimeError::type_err("ListLen requires list or tuple")),
                    },
                    _ => return Err(RuntimeError::type_err("ListLen requires list or tuple")),
                };
                self.push_int(n as i64);
            }
            StepAction::IsInstance(type_name) => {
                let v = self.pop()?;
                self.push_bool(types::instance_is_a(self, &v, &type_name));
            }
            StepAction::MatchEq => {
                let b = self.pop()?;
                let a = self.pop()?;
                self.push_bool(match_values_equal(&a, &b));
            }
            StepAction::UnpackExact(n) => {
                let v = self.pop()?;
                let items = seq_items_for_unpack(&v)?;
                if items.len() != n {
                    return Err(RuntimeError::value_err(format!(
                        "expected {} values to unpack, got {}",
                        n,
                        items.len()
                    )));
                }
                for item in items {
                    self.push_value(item);
                }
            }
            StepAction::UnpackRest { before, after } => {
                let v = self.pop()?;
                let items = seq_items_for_unpack(&v)?;
                let need = before + after;
                if items.len() < need {
                    return Err(RuntimeError::value_err(format!(
                        "expected at least {} values to unpack, got {}",
                        need,
                        items.len()
                    )));
                }
                let rest_end = items.len() - after;
                for item in items.iter().take(before) {
                    self.push_value(item.clone());
                }
                let rest: Vec<Value> = items[before..rest_end].to_vec();
                self.push_value(Value::List(Shared::new(rest)));
                for item in items.iter().skip(rest_end) {
                    self.push_value(item.clone());
                }
            }
            StepAction::Rethrow => {
                if self.active_exception.is_none() {
                    return Err(RuntimeError::msg("rethrow outside except handler"));
                }
                self.try_stack.pop();
                return self.dispatch_to_handler().and_then(|ok| {
                    if ok {
                        Ok(())
                    } else {
                        Err(self.host_error_from_active())
                    }
                });
            }
            StepAction::TypeCheck => {
                let type_val = self.pop()?;
                let val = self.pop()?;
                if let Some(msg) = types::type_check_error(self, &val, &type_val) {
                    return self.raise_type_error(msg);
                }
                types::seal_container_contract(self, &val, &type_val);
                self.push_value(val);
            }
            StepAction::ResolveFuncTypes => {
                let v = self.pop()?;
                let Value::Function(f) = v else {
                    return Err(RuntimeError::type_err(
                        "ResolveFuncTypes expects a function",
                    ));
                };
                if f.types_resolved() {
                    self.push_value(Value::Function(f));
                } else {
                    let mut func = (*f).clone();
                    types::bind_function_annotations(self, &mut func)?;
                    self.push_value(Value::Function(Arc::new(func)));
                }
            }
            StepAction::FindMod(parts) => {
                // 首段走 loader；其余段按 getattr 链取子模块。
                let cur = module::find_module_segments(self, &parts)?;
                self.push_value(cur);
            }
            StepAction::FindModFile(path) => {
                let module = module::load_string_module(self, &path)?;
                self.push_value(module);
            }
            StepAction::RegisterExport(name) => {
                if let Some(ref exports) = self.module_init_exports {
                    let mut val = if let Some(v) = self.load_script_global_by_name(&name) {
                        v
                    } else {
                        self.load_name(&name)?
                    };
                    // NewVar 初值为 none；若 StoreGlobal 曾写错槽，script 槽可能仍是 none。
                    // 回退到 globals / load_name，避免静默导出 none。
                    if matches!(val, Value::None)
                        && let Ok(v) = self.load_name(&name)
                        && !matches!(v, Value::None)
                    {
                        val = v;
                    }
                    exports.borrow_mut().insert(name, val);
                }
            }
            StepAction::GoCall { argc } => {
                let callee = self.pop()?;
                let mut args = Vec::with_capacity(argc);
                for _ in 0..argc {
                    args.push(self.pop()?);
                }
                args.reverse();
                let task = self.spawn_task(callee, args);
                self.push_value(task);
            }
            StepAction::GoValue => {
                let v = self.pop()?;
                // `go f` 求值结果若仍是可调用值（例如 `go do() { ... }`），
                // 按零参调用执行；`go f()` 求值的是调用结果，不会走到这里。
                let callable = matches!(
                    &v,
                    Value::Function(_) | Value::Builtin(_) | Value::GenericFunction(_)
                );
                let task = if callable {
                    self.spawn_task(v, Vec::new())
                } else {
                    Self::task_from_value(v)
                };
                self.push_value(task);
            }
            StepAction::GoCallEx => {
                let callee = self.pop()?;
                let kwargs = match self.pop()? {
                    Value::Dict(d) => d.borrow().clone(),
                    _ => return Err(RuntimeError::type_err("GoCallEx requires kwargs dict")),
                };
                let args = match self.pop()? {
                    Value::List(l) => l.borrow().clone(),
                    _ => return Err(RuntimeError::type_err("GoCallEx requires arg list")),
                };
                let task = self.spawn_task_with_keywords(callee, args, kwargs);
                self.push_value(task);
            }
            StepAction::Await => {
                let v = self.pop()?;
                let result = self.await_value(v.clone())?;
                if self.debug_break_requested {
                    // 任务内调试停点：回绕 Await，让主循环返回 DebugBreak。
                    self.push_value(v);
                    if self.pc > 0 {
                        self.pc -= 1;
                    }
                    return Ok(());
                }
                if self.block_suspend {
                    self.block_suspend = false;
                    self.push_value(v);
                    if self.pc > 0 {
                        self.pc -= 1;
                    }
                    self.pending_suspend = true;
                    return Ok(());
                }
                self.push_value(result);
            }
            StepAction::Suspend => {
                if crate::ffi_extra::inline_callback_active() {
                    return Err(RuntimeError::io_err(
                        "inline C callback cannot suspend; use a cross-thread bridge request",
                    ));
                }
                self.fail_if_current_task_cancelled()?;
                self.budget_left = self.suspend_budget;
                if self.task_ctx.is_some() {
                    self.pending_suspend = true;
                } else {
                    self.scheduler_yield()?;
                }
            }
            StepAction::Yield => {
                let v = self.pop()?;
                self.generator_yield_value(v)?;
            }
            StepAction::YieldFrom => {
                let iterable = self.pop()?;
                self.generator_yield_from(iterable)?;
            }
            StepAction::SelectTryRecv => {
                let ch = self.pop()?;
                let inner = match ch {
                    Value::Channel(inner) => inner,
                    Value::Stream(s) => match &*s.borrow() {
                        crate::value::StreamInner::Channel(inner) => inner.clone(),
                        crate::value::StreamInner::Iter(it) => {
                            match select_try_recv_from_iter(it)? {
                                Some(Some(v)) => {
                                    self.push_value(v);
                                    self.push_value(Value::Bool(true));
                                    return Ok(());
                                }
                                Some(None) => {
                                    self.push_value(Value::None);
                                    self.push_value(Value::Bool(true));
                                    return Ok(());
                                }
                                None => {
                                    self.push_value(Value::Bool(false));
                                    return Ok(());
                                }
                            }
                        }
                    },
                    _ => {
                        return Err(RuntimeError::type_err(
                            "select recv expects Channel or Stream",
                        ));
                    }
                };
                let outcome = inner.borrow_mut().try_recv();
                match outcome {
                    Some(Some(v)) => {
                        // M:N 下阻塞的发送方挂在 sync_parked，需广播状态变化唤醒。
                        self.mn.notify_all();
                        self.push_value(v);
                        self.push_value(Value::Bool(true));
                    }
                    Some(None) => {
                        self.mn.notify_all();
                        self.push_value(Value::None);
                        self.push_value(Value::Bool(true));
                    }
                    None => {
                        self.push_value(Value::Bool(false));
                    }
                }
            }
            StepAction::SelectTrySend => {
                let val = self.pop()?;
                let ch = self.pop()?;
                let Value::Channel(inner) = ch else {
                    return Err(RuntimeError::type_err("select send expects Channel"));
                };
                let outcome = inner.borrow_mut().try_send(val);
                match outcome {
                    Some(Ok(())) => {
                        self.mn.notify_all();
                        self.push_value(Value::None);
                        self.push_value(Value::Bool(true));
                    }
                    Some(Err(())) | None => self.push_value(Value::Bool(false)),
                }
            }
            StepAction::SelectPollTask => {
                let v = self.pop()?;
                let Value::Task(task) = v else {
                    // 非 Task：视为已完成
                    self.push_value(v);
                    self.push_value(Value::Bool(true));
                    return Ok(());
                };
                let state = task.borrow().state.clone();
                match state {
                    TaskState::Done(r) => {
                        self.push_value(r);
                        self.push_value(Value::Bool(true));
                    }
                    TaskState::Failed(e) => {
                        self.throw_value(e)?;
                    }
                    _ => {
                        self.push_value(Value::Bool(false));
                    }
                }
            }
            StepAction::MakeDeadline => {
                let secs = self.pop()?;
                let dl = crate::concurrency::deadline_from_secs(&secs)?;
                self.push_value(dl);
            }
            StepAction::SelectPollDeadline => {
                let dl = self.pop()?;
                let ready = crate::concurrency::poll_deadline_ready(&dl)?;
                if ready {
                    self.push_value(Value::None);
                    self.push_value(Value::Bool(true));
                } else {
                    self.push_value(Value::Bool(false));
                }
            }
            StepAction::SelectIdle(n) => {
                let mut deadlines = Vec::with_capacity(n);
                for _ in 0..n {
                    deadlines.push(self.pop()?);
                }
                deadlines.reverse();
                // 先推进墙钟（最近 sleep），再让其它任务跑；任务内 sleep 已协作切片，不会长时间霸住。
                crate::concurrency::sleep_until_nearest_deadline(&deadlines, SELECT_IDLE_CAP_MS)?;
                self.scheduler_yield()?;
            }
            StepAction::SelectBegin(n) => {
                self.select_fair_order.clear();
                self.select_fair_order.extend(0..n);
                // Fisher–Yates + 无偏取模（Lemire），避免书写顺序饿死。
                if n > 1 {
                    for i in (1..n).rev() {
                        let j = self.select_rng_below(i + 1);
                        self.select_fair_order.swap(i, j);
                    }
                }
                self.select_fair_pos = 0;
            }
            StepAction::SelectNextIndex => {
                if self.select_fair_pos >= self.select_fair_order.len() {
                    self.push_value(Value::Num(Num::Small(-1)));
                } else {
                    let idx = self.select_fair_order[self.select_fair_pos];
                    self.select_fair_pos += 1;
                    self.push_value(Value::Num(Num::Small(idx as i64)));
                }
            }
        }
        Ok(())
    }

    pub(super) fn raise_type_error(&mut self, message: String) -> Result<()> {
        let exc = exceptions::make_exception(self, "TypeError", message)?;
        self.throw_value(exc)
    }

    pub(super) fn pop(&mut self) -> Result<Value> {
        Ok(self.pop_sv()?.into_value())
    }

    pub(super) fn enter_scope(&mut self) {
        self.locals_stack.push(Vec::new());
        self.name_to_slot.push(None);
        self.local_consts.push(LocalConstState::default());
    }

    pub(super) fn leave_scope(&mut self) {
        if let Some(frame) = self.locals_stack.pop() {
            self.recycle_local_frame(frame);
            self.name_to_slot.pop();
            self.local_consts.pop();
        }
    }
}
