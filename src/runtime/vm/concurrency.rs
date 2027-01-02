//! 任务纤程、调度、await、通道/锁/超时与同步原语。

use super::support::*;
use super::*;

impl Vm {
    pub(crate) fn spawn_task(&mut self, callable: Value, args: Vec<Value>) -> Value {
        self.spawn_task_with_keywords(callable, args, DictMap::new())
    }

    pub(super) fn spawn_task_with_keywords(
        &mut self,
        callable: Value,
        args: Vec<Value>,
        kwargs: DictMap,
    ) -> Value {
        // go 任务可能经 SharedMap / module_env 读顶层绑定；刷平行槽。
        self.flush_script_globals_to_map();
        self.publish_script_globals();
        let task = Shared::new(TaskInner::pending_with_keywords(callable, args, kwargs));
        self.inherit_timeout_scopes(&task);
        self.enqueue_new_task(task.clone());
        Value::Task(task)
    }

    /// 新 `go` / TaskGroup：M:N 进全局 injector，主线程与 helper 公平取完整任务。
    pub(super) fn enqueue_new_task(&mut self, task: Shared<TaskInner>) {
        if self.mn_parallel {
            self.mn.push_task(task);
        } else {
            self.ready_tasks.push_back(task);
        }
    }

    /// 时间片挂起后重入队：留在本 worker local，保持亲和、避免无谓迁移。
    pub(super) fn enqueue_task(&mut self, task: Shared<TaskInner>) {
        if self.mn_parallel {
            // M:N：injector 不可遍历，靠弱表给 GC 补根；挂起重入队是热路径。
            self.mn.note_scheduled_task(&task);
            self.local_worker.push(task);
            self.mn.note_local_task_pushed();
            self.mn.notify_one();
        } else {
            // M:1：就绪队列 + task_fibers 已是完整根，避免每次挂起抢 scheduled_tasks 锁。
            self.ready_tasks.push_back(task);
        }
    }

    pub(super) fn take_ready_task(&mut self) -> Option<Shared<TaskInner>> {
        for task in self.mn.take_due_sleepers() {
            self.enqueue_task(task);
        }
        loop {
            let task = if self.mn_parallel {
                self.mn.steal_task(&self.local_worker)
            } else {
                self.ready_tasks.pop_front()
            }?;
            // await / synchronization may have queued a duplicate before the task parked.
            if self.mn.is_sleeping(&task) {
                continue;
            }
            if self.mn_parallel {
                // 与 scheduler_run_task 末尾的 note_task_done 配对（死锁检测）。
                self.mn.note_task_taken();
            }
            return Some(task);
        }
    }

    pub(super) fn fiber_insert(&mut self, key: usize, fiber: TaskFiber) {
        if self.mn_parallel {
            self.mn.fibers.lock().insert(key, fiber);
        } else {
            self.task_fibers.insert(key, fiber);
        }
    }

    pub(super) fn fiber_take(&mut self, key: usize) -> Option<TaskFiber> {
        if self.mn_parallel {
            self.mn.fibers.lock().remove(&key)
        } else {
            self.task_fibers.remove(&key)
        }
    }

    #[cfg(feature = "python")]
    pub(crate) fn clear_python_context(&mut self) {
        self.globals.clear();
        self.functions.clear();
        self.module_cache.clear();
        self.script_globals.clear();
        self.script_local_to_global.clear();
        self.script_global_names.clear();
        self.reset_execution();
    }

    #[cfg(feature = "python")]
    pub(crate) fn fork_python_context(&self) -> Self {
        let mut vm = self.fork_worker_inner(false);
        vm.mn = MnScheduler::new(1);
        vm.mn.register_stealer(vm.local_worker.stealer());
        vm.mn_parallel = false;
        vm.mn_primary = true;
        vm.ffi_cfg = self.ffi_cfg.detached();
        vm
    }

    #[cfg(feature = "python")]
    pub(crate) fn python_host_operation(
        &mut self,
        op: u32,
        value: Value,
        args: Vec<Value>,
    ) -> Result<Value> {
        use optive_python_abi as abi;
        match op {
            abi::EVAL => match args.first() {
                Some(Value::Text(code)) => crate::run_source_in_vm(self, code, "<python>"),
                _ => Err(RuntimeError::type_err("eval expects source text")),
            },
            abi::LOAD => match args.first() {
                Some(Value::Text(path)) => crate::module::load_string_module(self, path),
                _ => Err(RuntimeError::type_err("load expects a path")),
            },
            abi::GET => match args.first() {
                Some(Value::Text(name)) => get_attr(self, &value, name),
                _ => Err(RuntimeError::type_err("attribute name must be text")),
            },
            abi::SET => match args.as_slice() {
                [Value::Text(name), val] => {
                    set_field(self, &value, name, val.clone()).map(|_| Value::None)
                }
                _ => Err(RuntimeError::type_err("invalid attribute assignment")),
            },
            abi::CALL => {
                let count = args
                    .first()
                    .and_then(|v| match v {
                        Value::Num(n) => n.to_i64(),
                        _ => None,
                    })
                    .ok_or_else(|| RuntimeError::type_err("invalid bridge argument count"))?
                    as usize;
                if args.len() < count + 1 || !(args.len() - count - 1).is_multiple_of(2) {
                    return Err(RuntimeError::type_err("invalid bridge arguments"));
                }
                let positional = args[1..count + 1].to_vec();
                let mut kwargs = DictMap::new();
                for pair in args[count + 1..].as_chunks::<2>().0 {
                    kwargs.insert(ValueKey::from_value(&pair[0])?, pair[1].clone());
                }
                match self.call_value_poll(value, positional, kwargs)? {
                    InterpreterResult::Value(value) => Ok(value.unwrap_or(Value::None)),
                    _ => Err(RuntimeError::msg(
                        "bridge call suspended without a continuation",
                    )),
                }
            }
            abi::MAGIC => {
                let Some(Value::Text(method)) = args.first() else {
                    return Err(RuntimeError::type_err("invalid magic method"));
                };
                let rest = args[1..].to_vec();
                match self.try_call_magic(&value, method, rest) {
                    Some(result) => result,
                    None => Err(RuntimeError::unsupported("protocol not implemented")),
                }
            }
            abi::SLICE_GET => slice_get(self, &value, &args[0], &args[1], &args[2]),
            abi::SLICE_SET => {
                slice_set(self, &value, &args[0], &args[1], &args[2], args[3].clone())
                    .map(|_| Value::None)
            }
            abi::DEL_ATTR => match args.first() {
                Some(Value::Text(name)) => del_attr(self, &value, name).map(|_| Value::None),
                _ => Err(RuntimeError::type_err("attribute name must be text")),
            },
            abi::DELETE => del_index(self, &value, &args[0]).map(|_| Value::None),
            abi::INDEX => index_value(self, &value, &args[0]),
            abi::INDEX_SET => {
                index_set(self, &value, &args[0], args[1].clone()).map(|_| Value::None)
            }
            abi::ITER => self.to_iterator_shared(&value).map(Value::Iterator),
            abi::NEXT => {
                let iterator = self.to_iterator_shared(&value)?;
                self.advance_iterator(&iterator)?
                    .ok_or_else(|| RuntimeError::stop_iteration("iterator exhausted"))
            }
            abi::TRUTH => self.value_is_truthy(&value).map(Value::Bool),
            abi::REPR | abi::STR => {
                let method = if op == abi::STR {
                    "__str__"
                } else {
                    "__repr__"
                };
                if self.struct_has_method(&value, method) {
                    return self.call_struct_method(&value, method, vec![]);
                }
                Ok(Value::Text(crate::runtime::python::proxy_repr(&value)))
            }
            abi::LENGTH => match self.try_call_magic(&value, "__len__", vec![]) {
                Some(result) => result,
                None => Err(RuntimeError::type_err("object has no length")),
            },
            _ => Err(RuntimeError::msg("unsupported bridge operation")),
        }
    }

    /// 为 M:N 辅助线程复制一份可共享 globals/注册表的 Vm。
    pub(super) fn fork_worker(&self) -> Self {
        self.fork_worker_inner(true)
    }

    pub(super) fn fork_worker_inner(&self, register: bool) -> Self {
        let local_worker = scheduler::new_local_worker();
        if register {
            self.mn.register_stealer(local_worker.stealer());
        }
        Self {
            code: Arc::new(Vec::new()),
            hot_ops: Arc::from([]),
            hot_args: Arc::from([]),
            active_lightweight_func: None,
            stack: Vec::with_capacity(STACK_INIT_CAP),
            stack_sp: 0,
            globals: self.globals.clone(),
            locals_stack: Vec::new(),
            name_to_slot: Vec::new(),
            local_consts: Vec::new(),
            func_stack: Vec::new(),
            func_frames: Vec::new(),
            pc: 0,
            active_line_map: Arc::new(Vec::new()),
            active_column_map: Arc::new(Vec::new()),
            struct_defs: self.struct_defs.clone(),
            struct_constructions: Vec::new(),
            enum_defs: self.enum_defs.clone(),
            variant_defs: self.variant_defs.clone(),
            functions: self.functions.clone(),
            macros: self.macros.clone(),
            const_macro_names: self.const_macro_names.clone(),
            try_stack: Vec::new(),
            sync_call_floors: Vec::new(),
            active_exception: None,
            scheduler_exception_roots: Vec::new(),
            iterators: Vec::new(),
            const_names: self.const_names.clone(),
            pending_const: FxHashSet::default(),
            module_cache: self.module_cache.clone(),
            builtin_modules: self.builtin_modules.clone(),
            module_init_exports: None,
            macro_eval_scopes: Vec::new(),
            convert_tables: self.convert_tables.clone(),
            source_file: self.source_file.clone(),
            current_source: self.current_source.clone(),
            last_error_stack: Vec::new(),
            keep_task_error_stack: false,
            import_base: self.import_base.clone(),
            dep_map: self.dep_map.clone(),
            current_package_id: self.current_package_id.clone(),
            package_root: self.package_root.clone(),
            bundle: self.bundle.clone(),
            overload_tables: self.overload_tables.clone(),
            primitive_methods: self.primitive_methods.clone(),
            user_call_frames: Vec::new(),
            user_call_deferred: false,
            nested_user_call_suspended: false,
            script_global_names: self.script_global_names.clone(),
            script_globals: self.script_globals.clone(),
            script_global_index: self.script_global_index.clone(),
            script_frame_slots: self.script_frame_slots,
            script_local_to_global: self.script_local_to_global.clone(),
            local_fn_hot: Vec::new(),
            annotation_bind_env: None,
            local_frame_pool: Vec::new(),
            call_args_buf: Vec::with_capacity(CALL_ARGS_BUF_INIT_CAP),
            fast_ret_pcs: Vec::with_capacity(FAST_RET_PCS_INIT_CAP),
            fast_ret_sp: 0,
            lw_slots: Vec::with_capacity(LW_SLOTS_INIT_CAP),
            lw_bases: Vec::with_capacity(LW_BASES_INIT_CAP),
            lw_bases_sp: 0,
            lw_sp: 0,
            lw_base: 0,
            lw_depth: 0,
            lw_entry_pc: 0,
            lw_frame_slots: 0,
            cached_max_depth: self.cached_max_depth,
            pending_ret: None,
            hot_failed: false,
            hot_error: None,
            gc: self.gc.clone(),
            gc_threshold: self.gc_threshold,
            list_element_contracts: self.list_element_contracts.clone(),
            dict_contracts: self.dict_contracts.clone(),
            set_element_contracts: self.set_element_contracts.clone(),
            protocols: self.protocols.clone(),
            ready_tasks: VecDeque::new(),
            task_fibers: FxHashMap::default(),
            mn: self.mn.clone(),
            local_worker,
            mn_parallel: true,
            mn_primary: false,
            mn_idle_rounds: 0,
            seen_global_write_seq: 0,
            select_fair_order: Vec::new(),
            select_fair_pos: 0,
            select_rng: 0x00C0_FFEE_u64 ^ std::time::Instant::now().elapsed().as_nanos() as u64,
            debug_break_requested: false,
            debug_paused_tasks: Vec::new(),
            gc_auto_cooldown_until: None,
            gc_auto_cooldown_hold_count: 0,
            sched_depth: 0,
            block_suspend: false,
            sync_blocked: false,
            sync_wait_epoch: u64::MAX,
            call_retry_armed: false,
            ffi_cfg: self.ffi_cfg.clone(),
            ffi_wait: None,
            native_wait: None,
            pending_poll_retry: None,
            sync_wait_resume: None,
            native_wait_deadline: None,
            main_timeouts: Vec::new(),
            pending_timeout: false,
            task_ctx: None,
            in_ffi_callback: false,
            suspend_budget: clamp_suspend_budget(self.suspend_budget),
            budget_left: clamp_suspend_budget(self.suspend_budget),
            pending_suspend: false,
            pending_main_yield: false,
            script_globals_map_dirty: false,
            generator_resuming: false,
            active_generator: None,
            generator_run: Vec::new(),
            pending_gen_yield: None,
            debug: self.debug.clone(),
            debug_active: self.debug_active,
            cover: self.cover.clone(),
            cover_active: self.cover_active,
            test_case_log: Vec::new(),
            test_tmp_dirs: Vec::new(),
            has_const_names: self.has_const_names,
            has_pending_const: self.has_pending_const,
            caps: self.caps.clone(),
            host_caps: self.host_caps.clone(),
            argv_override: self.argv_override.clone(),
            output_sink: self.output_sink.clone(),
            debug_eval_budget: None,
            host_cancel: self.host_cancel.clone(),
            metrics: self.metrics.clone(),
            metrics_active: self.metrics_active,
            jit: self.jit.fork(),
        }
    }

    /// 返回成功启动的 helper 数；单个失败仅告警，由调用方决定是否降级。
    pub(super) fn spawn_helper_workers(&self) -> usize {
        let n = self.mn.worker_count();
        let mut started = 0usize;
        for i in 1..n {
            let mut worker_vm = self.fork_worker();
            let mn = self.mn.clone();
            match std::thread::Builder::new()
                .name(format!("optive-w{i}"))
                .spawn(move || {
                    crate::gc::install_current_gc(worker_vm.gc.clone());
                    while !mn.is_shutdown() {
                        worker_vm.poll_gc_safepoint();
                        if let Some(task) = worker_vm.take_ready_task() {
                            let _ = worker_vm.scheduler_run_task(task);
                        } else {
                            worker_vm.poll_gc_safepoint();
                            mn.wait_brief();
                        }
                    }
                    crate::gc::clear_current_gc();
                }) {
                Ok(_) => {
                    // 在父线程登记：避免 STW 在 helper 尚未执行 mark 前按 need=0 误判成功。
                    self.mn.mark_helper_started();
                    started += 1;
                }
                Err(e) => {
                    eprintln!("optive: failed to spawn helper worker {i}: {e}");
                }
            }
        }
        started
    }

    /// 阻塞等待时：
    /// - 已在任务纤程内（`sched_depth>0`）：**禁止再入** `scheduler_run_one`
    ///   （嵌套 capture 会破坏外层栈）；改为挂起本任务，让外层调度器继续；
    /// - 否则 wait-as-worker：**一次只跑一个**就绪任务再回到等待条件。
    ///   M:N 若在此把 injector 抽干，helper 还在 `wait_brief` 时主线程会把
    ///   全部 CPU `go` 串行做完（Criterion `par/2` 会在 ~1× 与 ~2× 两档间跳）。
    pub(crate) fn wait_or_deadlock(&mut self, msg: &str) -> Result<()> {
        self.poll_gc_safepoint();
        self.check_timeout()?;
        if self.debug_break_requested {
            return Ok(());
        }
        // 任务内阻塞：立即挂起并回绕 Call，由外层（主纤程/其它 worker）推进。
        // 若调用方记录了条件检查前的 epoch，则挂起时进入同步挂起表，等待状态变化唤醒。
        if self.sched_depth > 0 && self.task_ctx.is_some() {
            self.block_suspend = true;
            // M:1 保持原有协作重入队语义；仅 M:N 使用调度器挂起表，避免跨核空转抢占。
            self.sync_blocked = self.mn_parallel && self.sync_wait_epoch != u64::MAX;
            return Ok(());
        }
        let wait_epoch = self.sync_wait_epoch;
        if self.scheduler_run_one()? || self.debug_break_requested {
            return Ok(());
        }
        // A parked timer is future work, not deadlock. Do not repeatedly run sleeping fibers.
        // 纤程自己的等待截止时间（*_timeout 等待）同样需要定时唤醒，不能当作死锁。
        let own_until = self.sync_wait_deadline();
        let next_timer = match (self.mn.next_sleep_deadline(), own_until) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        if let Some(until) = next_timer {
            self.fail_if_host_cancelled()?;
            self.poll_gc_safepoint();
            let wake = self
                .nearest_timeout_deadline()
                .map_or(until, |deadline| deadline.min(until));
            let timeout = wake
                .saturating_duration_since(std::time::Instant::now())
                .min(COOP_SLEEP_SLICE);
            self.mn.wait_for_change(timeout, wait_epoch);
            self.mn_idle_rounds = 0;
            return Ok(());
        }
        if self.mn_parallel {
            // 其它 OS worker 可能正在跑 CPU 任务；不能仅凭「本线程无就绪」判死锁。
            // 静默判据：无任何线程在执行任务（busy==0）且各级队列均为空。
            // Sleeping tasks were handled above through their timers; FFI / other waits
            // still have runnable polling fibers or a busy worker. 连续静默若干轮（覆盖取任务瞬间的竞态窗口）
            // 后才报死锁。
            let quiescent = !self.mn.is_shutdown() && self.mn.busy() == 0 && self.mn.queues_empty();
            if quiescent {
                self.mn_idle_rounds += 1;
                if self.mn_idle_rounds >= MN_DEADLOCK_IDLE_ROUNDS {
                    self.mn_idle_rounds = 0;
                    let detail = format!(
                        "{msg} (workers={} busy={} queues_empty=true; cannot detect CPU livelock)",
                        self.mn.worker_count(),
                        self.mn.busy()
                    );
                    return Err(RuntimeError::deadlock(detail));
                }
            } else {
                self.mn_idle_rounds = 0;
            }
            self.poll_gc_safepoint();
            self.mn
                .wait_for_change(std::time::Duration::from_millis(2), wait_epoch);
            return Ok(());
        }
        Err(RuntimeError::deadlock(msg))
    }

    pub(crate) fn has_native_wait(&self) -> bool {
        self.native_wait.is_some()
    }

    pub(crate) fn finish_cooperative_poll(&mut self) {
        if matches!(self.sync_wait_resume, Some(SyncWaitResume::Sleep { .. })) {
            self.sync_wait_resume = None;
        }
    }

    /// Resume an already prepared native operation without rebuilding its resources.
    pub(crate) fn resume_blocking<T: Send + 'static>(&mut self) -> Result<Option<T>> {
        let pending = self
            .native_wait
            .take()
            .ok_or_else(|| RuntimeError::msg("internal error: native wait missing on resume"))?;
        self.poll_native_wait(pending)
    }

    pub(super) fn poll_native_wait<T: Send + 'static>(
        &mut self,
        pending: Arc<crate::runtime::io_pool::Pending>,
    ) -> Result<Option<T>> {
        if let Some(result) = pending.take::<T>() {
            self.sync_wait_resume = None;
            return result.map(Some);
        }
        self.native_wait = Some(pending);
        // Timer parking avoids an always-runnable polling fiber / busy spin.
        self.sync_wait_resume = Some(SyncWaitResume::Sleep {
            until: std::time::Instant::now() + std::time::Duration::from_millis(2),
        });
        self.block_suspend = true;
        Ok(None)
    }

    /// `None` means that the builtin must return without doing any more work;
    /// its call is retried with the original arguments after fiber resumption.
    /// The job must own native data only, never VM state or GC-managed Values.
    pub(crate) fn run_blocking<T: Send + 'static>(
        &mut self,
        job: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<Option<T>> {
        self.run_native_wait(None, false, false, job)
    }

    pub(crate) fn run_http_blocking<T: Send + 'static>(
        &mut self,
        job: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<Option<T>> {
        self.run_native_wait(None, false, true, job)
    }

    pub(crate) fn run_serial_blocking<T: Send + 'static>(
        &mut self,
        queue: &Arc<crate::runtime::io_pool::SerialQueue>,
        closing: bool,
        job: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<Option<T>> {
        self.run_native_wait(Some(queue), closing, false, job)
    }

    pub(super) fn run_native_wait<T: Send + 'static>(
        &mut self,
        queue: Option<&Arc<crate::runtime::io_pool::SerialQueue>>,
        closing: bool,
        server: bool,
        job: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<Option<T>> {
        self.fail_if_current_task_cancelled()?;
        let in_task = self.sched_depth > 0 && self.task_ctx.is_some();
        let pending = if in_task {
            self.native_wait.take()
        } else {
            None
        };
        let pending = match pending {
            Some(pending) => pending,
            None => {
                let scheduler = Arc::downgrade(&self.mn);
                let wake = move || {
                    if let Some(scheduler) = scheduler.upgrade() {
                        scheduler.notify_all();
                    }
                };
                match queue {
                    Some(queue) => queue.submit(closing, job, wake)?,
                    None if server => crate::runtime::io_pool::submit_http(job, wake)?,
                    None => crate::runtime::io_pool::submit(job, wake)?,
                }
            }
        };
        if in_task {
            return self.poll_native_wait(pending);
        }
        let previous_deadline = self.native_wait_deadline;
        let result = (|| loop {
            if let Some(result) = pending.take::<T>() {
                return result.map(Some);
            }
            self.fail_if_host_cancelled()?;
            self.check_timeout()?;
            self.native_wait_deadline = Some(std::time::Instant::now() + COOP_SLEEP_SLICE);
            self.poll_gc_safepoint();
            if !self.scheduler_run_one()? {
                self.mn.wait_for(std::time::Duration::from_millis(2));
            }
        })();
        self.native_wait_deadline = previous_deadline;
        result
    }

    /// 将 callee/args 压回栈并把 PC 拨回 Call，供挂起恢复后重试。
    pub(super) fn arm_call_retry_with_keywords(
        &mut self,
        callee: Value,
        args: Vec<Value>,
        kwargs: DictMap,
    ) {
        // `Call` / `CallList` / `CallEx` 从栈取 callee；`CallGlobal` / `CallSelf` 自取目标。
        // 若误压 callee，重入 `CallGlobal` 时会把函数当成第一个实参（如 convert function to u32）。
        let call_pc = self.pc.saturating_sub(1);
        match self.code.get(call_pc) {
            Some(Instruction::CallEx) => {
                self.push_value(Value::List(Shared::new(args)));
                self.push_value(Value::Dict(Shared::new(kwargs)));
            }
            Some(Instruction::CallList) => self.push_value(Value::List(Shared::new(args))),
            _ => {
                for arg in args {
                    self.push_value(arg);
                }
            }
        }
        let push_callee = !matches!(
            self.code.get(call_pc),
            Some(Instruction::CallGlobal { .. } | Instruction::CallSelf { .. })
        );
        if push_callee {
            self.push_value(callee);
        }
        self.pc = call_pc;
        self.pending_suspend = true;
        self.call_retry_armed = true;
    }

    pub(crate) fn task_from_value(value: Value) -> Value {
        if matches!(value, Value::Task(_)) {
            return value;
        }
        Value::Task(Shared::new(TaskInner::done(value)))
    }

    #[inline(always)]
    pub(super) fn tick_budget(&mut self) {
        // wrapping_sub: avoid per-insn overflow-check branches; refill when exhausted.
        // 热循环（H_GOTO）每次迭代都进这里：不要在预算未耗尽时读 STW 原子，
        // 否则 M:N 每条回跳都多一次跨核缓存行探测，串行路径没有这笔税。
        // STW 仍在预算耗尽时 poll（默认 8192 tick 内停车）。
        self.budget_left = self.budget_left.wrapping_sub(1);
        if self.budget_left != 0 {
            return;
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
        if self.fire_expired_timeout() {
            self.pending_timeout = true;
        }
        // 安全点与时间片解耦：M:N 下仅当本 worker 或 injector 仍有其它活时才挂起。
        if !self.should_timeslice_preempt() {
            return;
        }
        if self.task_ctx.is_some() {
            self.pending_suspend = true;
        } else if self.mn_parallel || !self.ready_tasks.is_empty() {
            self.pending_main_yield = true;
        }
    }

    /// M:1 保持协作切片；M:N 仅当本 worker local 还有其它就绪任务时让出。
    ///
    /// 不读 `Injector::is_empty()`：该方法允许把空队列报成非空，会让时间片永远开着。
    /// injector 里的活由空闲 worker 自己去偷，不必打断正在跑的独占 CPU 任务。
    #[inline]
    pub(super) fn should_timeslice_preempt(&self) -> bool {
        if crate::ffi_extra::inline_callback_active() {
            return false;
        }
        if !self.mn_parallel {
            return true;
        }
        let timer = self.mn.next_sleep_deadline();
        if self.native_wait_deadline.is_some() || timer.is_some() {
            let now = std::time::Instant::now();
            if self.native_wait_deadline.is_some_and(|until| now >= until)
                || timer.is_some_and(|until| now >= until)
            {
                return true;
            }
        }
        !self.local_worker.is_empty()
    }

    pub(super) fn task_ptr_key(task: &Shared<TaskInner>) -> usize {
        task.as_ptr() as usize
    }

    pub(super) fn snapshot_task_ctx(task: Shared<TaskInner>, vm: &Self) -> TaskRunCtx {
        TaskRunCtx {
            task,
            stop_ucf: vm.user_call_frames.len(),
            stop_locals: vm.locals_stack.len(),
            stop_nts: vm.name_to_slot.len(),
            stop_stack: vm.stack_sp,
            stop_func_stack: vm.func_stack.len(),
            stop_func_frames: vm.func_frames.len(),
            stop_try: vm.try_stack.len(),
            stop_iters: vm.iterators.len(),
            stop_fast_ret: vm.fast_ret_sp,
            stop_lw_bases: vm.lw_bases_sp,
            stop_lw_sp: vm.lw_sp,
            stop_lw_depth: vm.lw_depth,
            stop_lw_base: vm.lw_base,
            stop_lw_entry_pc: vm.lw_entry_pc,
            stop_lw_frame_slots: vm.lw_frame_slots,
            host_code: vm.code.clone(),
            host_hot_ops: vm.hot_ops.clone(),
            host_hot_args: vm.hot_args.clone(),
            host_pc: vm.pc,
            host_line_map: vm.active_line_map.clone(),
            host_column_map: vm.active_column_map.clone(),
            host_lightweight_func: vm.active_lightweight_func.clone(),
        }
    }

    pub(super) fn capture_fiber(&mut self, ctx: &TaskRunCtx) -> TaskFiber {
        let stack = if self.stack_sp > ctx.stop_stack {
            let mut s = Vec::with_capacity(self.stack_sp - ctx.stop_stack);
            for i in ctx.stop_stack..self.stack_sp {
                s.push(std::mem::replace(&mut self.stack[i], StackVal::Empty));
            }
            s
        } else {
            Vec::new()
        };
        // 防御：若错误路径已卸到 stop 以下，勿 panic（debug 仍断言）。
        fn split_at_or_empty<T>(v: &mut Vec<T>, stop: usize) -> Vec<T> {
            if v.len() >= stop {
                v.split_off(stop)
            } else {
                debug_assert!(false, "capture_fiber: len {} < stop {}", v.len(), stop);
                // release 下不变量被破坏会导致静默空帧；至少留可观测痕迹。
                eprintln!(
                    "optive internal: capture_fiber invariant broken (len {} < stop {})",
                    v.len(),
                    stop
                );
                Vec::new()
            }
        }
        let locals_stack = split_at_or_empty(&mut self.locals_stack, ctx.stop_locals);
        let name_to_slot = split_at_or_empty(&mut self.name_to_slot, ctx.stop_nts);
        let local_consts = split_at_or_empty(&mut self.local_consts, ctx.stop_nts);
        let user_call_frames = split_at_or_empty(&mut self.user_call_frames, ctx.stop_ucf);
        let func_stack = split_at_or_empty(&mut self.func_stack, ctx.stop_func_stack);
        let func_frames = split_at_or_empty(&mut self.func_frames, ctx.stop_func_frames);
        let try_stack = {
            let mut ts = split_at_or_empty(&mut self.try_stack, ctx.stop_try);
            for f in &mut ts {
                f.user_call_depth = f.user_call_depth.saturating_sub(ctx.stop_ucf);
                f.stack_sp = f.stack_sp.saturating_sub(ctx.stop_stack);
                f.iterators_len = f.iterators_len.saturating_sub(ctx.stop_iters);
                f.fast_ret_sp = f.fast_ret_sp.saturating_sub(ctx.stop_fast_ret);
            }
            ts
        };
        let iterators = split_at_or_empty(&mut self.iterators, ctx.stop_iters);

        let fast_ret_pcs = if self.fast_ret_sp > ctx.stop_fast_ret {
            self.fast_ret_pcs[ctx.stop_fast_ret..self.fast_ret_sp].to_vec()
        } else {
            Vec::new()
        };
        self.fast_ret_sp = ctx.stop_fast_ret;

        let lw_bases = if self.lw_bases_sp > ctx.stop_lw_bases {
            self.lw_bases[ctx.stop_lw_bases..self.lw_bases_sp]
                .iter()
                .map(|b| b.saturating_sub(ctx.stop_lw_sp))
                .collect()
        } else {
            Vec::new()
        };
        self.lw_bases_sp = ctx.stop_lw_bases;

        let lw_slots = if self.lw_sp > ctx.stop_lw_sp {
            let mut slots = Vec::with_capacity(self.lw_sp - ctx.stop_lw_sp);
            for i in ctx.stop_lw_sp..self.lw_sp {
                slots.push(std::mem::replace(&mut self.lw_slots[i], StackVal::Empty));
            }
            slots
        } else {
            Vec::new()
        };

        let fiber = TaskFiber {
            callback_context: self.callback_context(),
            active_exception: self.active_exception.take(),
            code: self.code.clone(),
            hot_ops: self.hot_ops.clone(),
            hot_args: self.hot_args.clone(),
            pc: self.pc,
            active_line_map: self.active_line_map.clone(),
            active_column_map: self.active_column_map.clone(),
            stack,
            locals_stack,
            name_to_slot,
            local_consts,
            user_call_frames,
            func_stack,
            func_frames,
            try_stack,
            iterators,
            fast_ret_pcs,
            lw_slots,
            lw_bases,
            lw_base: self.lw_base.saturating_sub(ctx.stop_lw_sp),
            lw_depth: self.lw_depth as isize - ctx.stop_lw_depth as isize,
            lw_entry_pc: self.lw_entry_pc,
            lw_frame_slots: self.lw_frame_slots,
            active_lightweight_func: self.active_lightweight_func.clone(),
            ffi_wait: self.ffi_wait.take(),
            native_wait: self.native_wait.take(),
            retry_poll: self.pending_poll_retry.take(),
            sync_wait_resume: self.sync_wait_resume.take(),
        };

        self.stack_sp = ctx.stop_stack;
        self.lw_sp = ctx.stop_lw_sp;
        self.lw_depth = ctx.stop_lw_depth;
        self.lw_base = ctx.stop_lw_base;
        self.lw_entry_pc = ctx.stop_lw_entry_pc;
        self.lw_frame_slots = ctx.stop_lw_frame_slots;

        // 始终恢复本 worker 切入任务前的代码指针（见 TaskRunCtx 注释）。
        self.code = ctx.host_code.clone();
        self.hot_ops = ctx.host_hot_ops.clone();
        self.hot_args = ctx.host_hot_args.clone();
        self.pc = ctx.host_pc;
        self.active_line_map = ctx.host_line_map.clone();
        self.active_column_map = ctx.host_column_map.clone();
        // 归还宿主的轻量函数归属：任务期间它被 setup/is_prime 等改写，
        // 宿主继续执行模块 hot 流时必须用自己切入前的值。
        self.active_lightweight_func = ctx.host_lightweight_func.clone();

        fiber
    }

    pub(super) fn install_fiber(&mut self, task: Shared<TaskInner>, mut fiber: TaskFiber) {
        let ctx = Self::snapshot_task_ctx(task, self);
        // 宿主切入前的轻量函数归属（snapshot 记录），任务 return 时应归还宿主。
        let host_lightweight_func = ctx.host_lightweight_func.clone();

        // 纤程可能从其它 worker 迁来：最底帧的 saved_* 仍是旧宿主（helper 上常为空）。
        // 改写为当前宿主，这样任务 return 时 restore_user_call_frame 不会清掉主模块代码。
        if let Some(frame) = fiber.user_call_frames.first_mut() {
            frame.saved_code = Some(self.code.clone());
            frame.saved_hot_ops = Some(self.hot_ops.clone());
            frame.saved_hot_args = Some(self.hot_args.clone());
            frame.saved_pc = self.pc;
            frame.saved_line_map = Some(self.active_line_map.clone());
            frame.saved_column_map = Some(self.active_column_map.clone());
            frame.saved_lightweight_func = host_lightweight_func;
            // 与 saved_code 相同：底帧的 lw 水位属于当前宿主，不是旧 worker。
            frame.saved_lw_depth = self.lw_depth;
            frame.saved_lw_base = self.lw_base;
            frame.saved_caps = self.caps.clone();
        }

        self.code = fiber.code;
        self.hot_ops = fiber.hot_ops;
        self.hot_args = fiber.hot_args;
        self.pc = fiber.pc;
        self.active_line_map = fiber.active_line_map;
        self.active_column_map = fiber.active_column_map;

        for sv in fiber.stack.drain(..) {
            self.op_push(sv);
        }
        self.locals_stack.append(&mut fiber.locals_stack);
        self.name_to_slot.append(&mut fiber.name_to_slot);
        self.local_consts.append(&mut fiber.local_consts);
        self.user_call_frames.append(&mut fiber.user_call_frames);
        self.func_stack.append(&mut fiber.func_stack);
        self.func_frames.append(&mut fiber.func_frames);
        for mut f in fiber.try_stack.drain(..) {
            f.user_call_depth += ctx.stop_ucf;
            f.stack_sp += ctx.stop_stack;
            f.iterators_len += ctx.stop_iters;
            f.fast_ret_sp += ctx.stop_fast_ret;
            self.try_stack.push(f);
        }
        self.iterators.append(&mut fiber.iterators);

        for pc in fiber.fast_ret_pcs.drain(..) {
            if self.fast_ret_sp >= self.fast_ret_pcs.len() {
                self.fast_ret_pcs.push(pc);
            } else {
                self.fast_ret_pcs[self.fast_ret_sp] = pc;
            }
            self.fast_ret_sp += 1;
        }
        let lw_base_offset = self.lw_sp;
        for b in fiber.lw_bases.drain(..) {
            let abs = lw_base_offset + b;
            if self.lw_bases_sp >= self.lw_bases.len() {
                self.lw_bases.push(abs);
            } else {
                self.lw_bases[self.lw_bases_sp] = abs;
            }
            self.lw_bases_sp += 1;
        }
        for sv in fiber.lw_slots.drain(..) {
            if self.lw_sp >= self.lw_slots.len() {
                self.lw_slots.push(sv);
            } else {
                self.lw_slots[self.lw_sp] = sv;
            }
            self.lw_sp += 1;
        }
        self.lw_base = ctx.stop_lw_sp + fiber.lw_base;
        self.lw_depth = (ctx.stop_lw_depth as isize + fiber.lw_depth).max(0) as usize;
        // `go` 入口走 `setup_user_call`，执行中 `lw_depth` 被置 0，LoadFast 走 locals_stack。
        // helper 上 stop=0 时相对深度也是 0；迁到带脚本帧的宿主会变成 1，误读脚本槽。
        if self
            .user_call_frames
            .last()
            .is_some_and(|f| f.pushed_name_frame)
        {
            self.lw_depth = 0;
        }
        self.lw_entry_pc = fiber.lw_entry_pc;
        self.lw_frame_slots = fiber.lw_frame_slots;
        // 恢复任务挂起时的轻量函数归属：`pc` 是该函数 hot ops 流的索引。
        // 多任务下若沿用宿主/其它任务残留值，会把 pc 套到错误指令流上执行。
        self.active_lightweight_func = fiber.active_lightweight_func.take();
        self.ffi_wait = fiber.ffi_wait.take();
        self.native_wait = fiber.native_wait.take();
        self.sync_wait_resume = fiber.sync_wait_resume.take();
        self.active_exception = fiber.active_exception.take();
        self.replace_callback_context(fiber.callback_context.clone());

        self.task_ctx = Some(ctx);
        self.budget_left = self.suspend_budget;
        self.pending_suspend = false;
    }

    pub(super) fn complete_task_suspend(&mut self) -> Result<InterpreterResult> {
        if crate::ffi_extra::inline_callback_active() {
            return Err(RuntimeError::io_err("inline C callback cannot suspend"));
        }
        self.pending_suspend = false;
        // 在取走 task_ctx 之前读取当前任务继承的最近超时截止时刻。
        let timeout_deadline = self.nearest_timeout_deadline();
        let Some(ctx) = self.task_ctx.take() else {
            return Err(RuntimeError::msg(
                "internal error: suspend without task context",
            ));
        };
        let key = Self::task_ptr_key(&ctx.task);
        let fiber = self.capture_fiber(&ctx);
        let mut sleep_until = match fiber.sync_wait_resume {
            Some(
                SyncWaitResume::Sleep { until }
                | SyncWaitResume::ChannelRecvTimeout { until }
                | SyncWaitResume::ChannelSendTimeout { until, .. }
                | SyncWaitResume::SemaphoreTimeout { until }
                | SyncWaitResume::Cond {
                    until: Some(until), ..
                }
                | SyncWaitResume::Barrier {
                    until: Some(until), ..
                },
            ) => Some(until),
            _ => None,
        };
        // 任务 sleep 的定时器也须在最近的超时截止点唤醒，才能及时投递取消。
        if let (Some(until), Some(deadline)) = (sleep_until, timeout_deadline) {
            sleep_until = Some(until.min(deadline));
        }
        self.fiber_insert(key, fiber);
        let sync_blocked = std::mem::take(&mut self.sync_blocked);
        let sync_epoch = std::mem::replace(&mut self.sync_wait_epoch, u64::MAX);
        let task = ctx.task.clone();
        if sync_blocked && sync_epoch != u64::MAX {
            // 同步原语阻塞：挂起后不再无条件重入队；由 notify_all 或超时定时器唤醒。
            let mut inner = task.borrow_mut();
            let abort = inner.should_abort_on_cancel();
            if abort {
                sleep_until = None;
            }
            let parked = if abort {
                false
            } else {
                self.mn.park_sync(task.clone(), sync_epoch)
            };
            inner.state = TaskState::Suspended;
            if parked {
                // 仅当超时作用域存在时登记截止定时器；普通唤醒依赖 notify_all。
                if let Some(until) = sleep_until.or(timeout_deadline) {
                    self.mn.park_sleep(task.clone(), until);
                }
            }
            drop(inner);
            if !parked {
                // 挂起前已有状态变化（或已取消）：立刻重试，不挂起。
                self.enqueue_task(task);
            }
            return Ok(InterpreterResult::Suspended);
        }
        if !self.mn_parallel && sync_epoch != u64::MAX {
            // M:1 任务同步等待：走协作重入队轮询（与无限等待一致），
            // 否则只挂定时器会被 notify_all 漏唤醒且直到截止才重查条件。
            sleep_until = None;
        }
        {
            let mut inner = task.borrow_mut();
            // Cancellation can arrive while the task is still Running, before park publication.
            if inner.should_abort_on_cancel() {
                sleep_until = None;
            }
            // Publish the timer and state while holding the task lock: a worker waking an
            // immediately-expiring timer cannot claim the task before it is Suspended.
            if let Some(until) = sleep_until {
                self.mn.park_sleep(task.clone(), until);
            }
            inner.state = TaskState::Suspended;
        }
        if sleep_until.is_none() {
            self.enqueue_task(task);
        }
        Ok(InterpreterResult::Suspended)
    }

    pub(crate) fn scheduler_run_one(&mut self) -> Result<bool> {
        self.flush_script_globals_to_map();
        while let Some(task) = self.take_ready_task() {
            if self.scheduler_run_task(task)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn scheduler_run_task(&mut self, task: Shared<TaskInner>) -> Result<bool> {
        // 与 take_ready_task 的 note_task_taken 配对；所有出口统一 -1。
        struct BusyGuard(Arc<MnScheduler>);
        impl Drop for BusyGuard {
            fn drop(&mut self) {
                self.0.note_task_done();
            }
        }
        let _busy = if self.mn_parallel {
            Some(BusyGuard(self.mn.clone()))
        } else {
            None
        };
        let key = Self::task_ptr_key(&task);
        // 认领：仅 Pending/Suspended 可进入 Running。重复入队的副本直接跳过。
        let state = {
            let mut inner = task.borrow_mut();
            // Recheck under the claim lock: a duplicate may have been taken just before
            // another worker parked this task for its next sleep.
            if self.mn.is_sleeping(&task) {
                return Ok(false);
            }
            match &inner.state {
                TaskState::Pending { .. } | TaskState::Suspended => {
                    std::mem::replace(&mut inner.state, TaskState::Running)
                }
                TaskState::Running | TaskState::Done(_) | TaskState::Failed(_) => {
                    return Ok(false);
                }
            }
        };
        // 必须在认领成功后刷新：上一 worker 先写 SharedMap / 递增 global_write_seq，
        // 再把任务状态改为 Suspended；此前刷新会在状态切换窗口读到旧全局值。
        if self.mn_parallel {
            if !self.mn_primary {
                self.mn.note_helper_run();
                self.pull_script_globals_if_helper();
            } else {
                // 主线程不 pull 快照，但 helper 的 StoreGlobal 只写了 SharedMap / 对方槽。
                let seq = self.mn.global_write_seq();
                if seq != self.seen_global_write_seq {
                    self.seen_global_write_seq = seq;
                    self.overlay_script_globals_from_map();
                }
                if self.local_fn_hot.is_empty() {
                    self.rebuild_local_fn_hot();
                }
            }
        }

        // 认领后若已取消：直接 Failed(Cancelled)，不跑用户代码。
        if task.borrow().should_abort_on_cancel() {
            let exc = match exceptions::make_exception(self, "Cancelled", "task cancelled") {
                Ok(v) => v,
                Err(_) => Value::Text("task cancelled".into()),
            };
            // 丢弃 Pending 载荷 / Suspended fiber，避免泄漏。
            if matches!(state, TaskState::Suspended) {
                let _ = self.fiber_take(key);
            }
            task.borrow_mut().state = TaskState::Failed(exc.clone());
            self.taskgroup_notify_finished(&task, Some(exc));
            self.mn.notify_all();
            return Ok(true);
        }

        let saved_ctx = self.task_ctx.take();
        let saved_callback_context = self.callback_context();
        let saved_exception = self.active_exception.take();
        if let Some(exc) = &saved_exception {
            self.scheduler_exception_roots.push(exc.clone());
        }
        let saved_budget = self.budget_left;
        let saved_pending = self.pending_suspend;
        let saved_pending_timeout = self.pending_timeout;
        let saved_block_suspend = self.block_suspend;
        let saved_sync_blocked = self.sync_blocked;
        let saved_sync_epoch = self.sync_wait_epoch;
        let saved_call_retry = self.call_retry_armed;
        let saved_ucd = self.user_call_deferred;
        let saved_nested_suspend = self.nested_user_call_suspended;
        self.pending_suspend = false;
        self.pending_timeout = false;
        // 任务内阻塞挂起不得泄漏到调用方（主 fiber 的 Channel.recv 等），
        // 否则调用方会误走 arm_call_retry / 把栈上残留的 Task 当成 recv 结果。
        self.block_suspend = false;
        self.sync_blocked = false;
        self.sync_wait_epoch = u64::MAX;
        // 任务内 Call 重试 / 延迟返回标志同样不得泄漏：任务体内 `arm_call_retry`
        // 留下的 `call_retry_armed`/`user_call_deferred` 会让宿主下一次 `Call`
        // 跳过压栈返回值（如 `ch.recv()` 结果），栈顶残留值被误绑定。
        self.call_retry_armed = false;
        self.user_call_deferred = false;
        self.nested_user_call_suspended = false;
        self.sched_depth = self.sched_depth.saturating_add(1);

        let run_result = (|| -> Result<Option<Value>> {
            match state {
                TaskState::Pending {
                    callable,
                    args,
                    kwargs,
                } => {
                    self.task_ctx = Some(Self::snapshot_task_ctx(task.clone(), self));
                    self.budget_left = self.suspend_budget;
                    match self.call_value_poll(callable, args, kwargs)? {
                        InterpreterResult::Value(v) => {
                            // 丢弃任务帧，保证不污染调用方（主 fiber / 外层任务）栈。
                            if let Some(ctx) = self.task_ctx.take() {
                                let _ = self.capture_fiber(&ctx);
                            }
                            Ok(Some(v.unwrap_or(Value::None)))
                        }
                        InterpreterResult::Suspended => Ok(None),
                        InterpreterResult::DebugBreak => {
                            self.park_task_for_debug();
                            Ok(None)
                        }
                        InterpreterResult::Yielded(v) => {
                            if let Some(ctx) = self.task_ctx.take() {
                                let _ = self.capture_fiber(&ctx);
                            }
                            Ok(Some(v))
                        }
                    }
                }
                TaskState::Suspended => {
                    let Some(mut fiber) = self.fiber_take(key) else {
                        return Err(RuntimeError::msg(
                            "internal error: suspended task missing fiber",
                        ));
                    };
                    if let Some((callable, args, kwargs)) = fiber.retry_poll.take() {
                        self.install_fiber(task.clone(), fiber);
                        match self.call_value_poll(callable, args, kwargs)? {
                            InterpreterResult::Value(v) => {
                                if let Some(ctx) = self.task_ctx.take() {
                                    let _ = self.capture_fiber(&ctx);
                                }
                                Ok(Some(v.unwrap_or(Value::None)))
                            }
                            InterpreterResult::Suspended => Ok(None),
                            InterpreterResult::DebugBreak => {
                                self.park_task_for_debug();
                                Ok(None)
                            }
                            InterpreterResult::Yielded(v) => {
                                if let Some(ctx) = self.task_ctx.take() {
                                    let _ = self.capture_fiber(&ctx);
                                }
                                Ok(Some(v))
                            }
                        }
                    } else {
                        self.install_fiber(task.clone(), fiber);
                        let stop = self.task_ctx.as_ref().map_or(0, |c| c.stop_ucf);
                        match self.run_interpreter(Some(stop))? {
                            InterpreterResult::Value(v) => {
                                if let Some(ctx) = self.task_ctx.take() {
                                    let _ = self.capture_fiber(&ctx);
                                }
                                Ok(Some(v.unwrap_or(Value::None)))
                            }
                            InterpreterResult::Suspended => Ok(None),
                            InterpreterResult::DebugBreak => {
                                self.park_task_for_debug();
                                Ok(None)
                            }
                            InterpreterResult::Yielded(v) => {
                                if let Some(ctx) = self.task_ctx.take() {
                                    let _ = self.capture_fiber(&ctx);
                                }
                                Ok(Some(v))
                            }
                        }
                    }
                }
                TaskState::Running | TaskState::Done(_) | TaskState::Failed(_) => {
                    unreachable!("claimed only Pending/Suspended")
                }
            }
        })();

        match run_result {
            Ok(Some(v)) => {
                if matches!(task.borrow().state, TaskState::Running) {
                    task.borrow_mut().state = TaskState::Done(v);
                    self.taskgroup_notify_finished(&task, None);
                }
            }
            Ok(None) => {}
            Err(e) => {
                let task_exception = self.active_exception.take();
                // 任务失败时同样回滚到 stop_*，避免残留栈槽破坏调用方的下一条指令。
                if let Some(ctx) = self.task_ctx.take() {
                    let _ = self.capture_fiber(&ctx);
                }
                let msg = e.message();
                let exc = task_exception.unwrap_or_else(|| {
                    match exceptions::make_exception_kind(self, e.kind(), msg) {
                        Ok(v) => v,
                        Err(_) => Value::Text(e.message().to_string()),
                    }
                });
                task.borrow_mut().state = TaskState::Failed(exc.clone());
                self.taskgroup_notify_finished(&task, Some(exc));
            }
        }

        self.sched_depth = self.sched_depth.saturating_sub(1);
        self.task_ctx = saved_ctx;
        if saved_exception.is_some() {
            self.scheduler_exception_roots.pop();
        }
        self.active_exception = saved_exception;
        self.budget_left = saved_budget;
        self.pending_suspend = saved_pending;
        self.pending_timeout = saved_pending_timeout;
        self.block_suspend = saved_block_suspend;
        self.sync_blocked = saved_sync_blocked;
        self.sync_wait_epoch = saved_sync_epoch;
        self.call_retry_armed = saved_call_retry;
        self.user_call_deferred = saved_ucd;
        self.nested_user_call_suspended = saved_nested_suspend;
        self.replace_callback_context(saved_callback_context);
        // 仅任务完成/失败是其他等待者关心的状态变化；挂起重试已由 enqueue_task / notify_all 处理。
        if matches!(
            task.borrow().state,
            TaskState::Done(_) | TaskState::Failed(_)
        ) {
            self.mn.notify_all();
        }
        Ok(true)
    }

    pub(crate) fn scheduler_yield(&mut self) -> Result<()> {
        self.check_timeout()?;
        self.flush_script_globals_to_map();
        // A timer may be the only source of ready work. M:1's queue-length bound must
        // include expired timers, otherwise `while (not task.done()) { suspend }` stalls.
        for task in self.mn.take_due_sleepers() {
            self.enqueue_task(task);
        }
        if self.mn_parallel {
            // 并行：与 M:1 一致，以「进入时本地队列长度」为上界跑一轮就绪任务。
            // 固定 64 次会让单个 sleep/IO 切片任务重入队后被反复抽干，
            // 饿死 select 主纤程的 deadline poll（tick 截止被拖到 channel 就绪之后）。
            let n = self.local_worker.len().max(1);
            for _ in 0..n {
                if !self.scheduler_run_one()? {
                    break;
                }
            }
        } else {
            let n = self.ready_tasks.len();
            for _ in 0..n {
                if !self.scheduler_run_one()? {
                    break;
                }
            }
        }
        Ok(())
    }

    /// 协作式让出：任务 fiber 设 `pending_suspend`（挂起并重回就绪队列），
    /// 主 fiber 设 `pending_main_yield`（跑一轮就绪任务后继续）。
    /// 供 `std.sync.yield` 与阻塞式 IO 内建在操作前后让出 CPU，避免长 IO 饿死其它 fiber。
    pub(crate) const fn request_cooperative_yield(&mut self) {
        self.budget_left = self.suspend_budget;
        if self.task_ctx.is_some() {
            self.pending_suspend = true;
        } else {
            self.pending_main_yield = true;
        }
    }

    /// Sleep parks a task on a timer; the main context drives runnable tasks while waiting.
    pub(crate) fn coop_sleep_secs(&mut self, secs: f64) -> Result<Value> {
        let secs = sanitize_coop_sleep_secs(secs);
        self.coop_sleep_duration(std::time::Duration::from_secs_f64(secs))
    }

    pub(crate) fn coop_sleep_ms(&mut self, ms: u64) -> Result<Value> {
        self.coop_sleep_duration(std::time::Duration::from_millis(ms))
    }

    pub(super) fn coop_sleep_duration(&mut self, total: std::time::Duration) -> Result<Value> {
        if crate::ffi_extra::inline_callback_active() && !total.is_zero() {
            return Err(RuntimeError::io_err("inline C callback cannot sleep"));
        }
        if total.is_zero() {
            return Ok(Value::None);
        }
        self.fail_if_current_task_cancelled()?;
        let in_task = self.task_ctx.is_some() || self.sched_depth > 0;
        if !in_task {
            return self.sleep_as_worker(total);
        }
        let now = std::time::Instant::now();
        let until = match self.sync_wait_resume {
            Some(SyncWaitResume::Sleep { until }) => until,
            _ => now.checked_add(total).unwrap_or(now + COOP_SLEEP_SLICE),
        };
        if now >= until {
            self.sync_wait_resume = None;
            return Ok(Value::None);
        }
        self.sync_wait_resume = Some(SyncWaitResume::Sleep { until });
        self.block_suspend = true;
        Ok(Value::None)
    }

    pub(super) fn sleep_as_worker(&mut self, total: std::time::Duration) -> Result<Value> {
        let now = std::time::Instant::now();
        let until = now.checked_add(total).unwrap_or(now + COOP_SLEEP_SLICE);
        let saved_deadline = self.native_wait_deadline;
        self.native_wait_deadline = Some(saved_deadline.map_or(until, |outer| outer.min(until)));
        let result = (|| {
            while std::time::Instant::now() < until {
                self.fail_if_host_cancelled()?;
                self.check_timeout()?;
                self.poll_gc_safepoint();
                if self.debug_break_requested {
                    break;
                }
                if self.scheduler_run_one()? {
                    continue;
                }
                let mut wake = self
                    .mn
                    .next_sleep_deadline()
                    .map_or(until, |timer| timer.min(until));
                if let Some(deadline) = self.nearest_timeout_deadline() {
                    wake = wake.min(deadline);
                }
                self.mn.wait_for(
                    wake.saturating_duration_since(std::time::Instant::now())
                        .min(COOP_SLEEP_SLICE),
                );
            }
            self.check_timeout()?;
            Ok(Value::None)
        })();
        self.native_wait_deadline = saved_deadline;
        result
    }

    pub(crate) fn await_value(&mut self, value: Value) -> Result<Value> {
        let Value::Task(task) = value else {
            return Ok(value);
        };
        loop {
            // 当前纤程自己的超时作用域到期优先于被等待子任务的 `Cancelled`：
            // 并行 worker 上子任务可能先一步因同一作用域失败为 `Cancelled`，
            // 若直接按任务状态重抛，作用域拥有者会看到 `Cancelled` 而非 `TimeoutError`。
            self.check_timeout()?;
            let epoch = self.mn.state_epoch();
            if task.borrow().should_abort_on_cancel()
                && !matches!(
                    task.borrow().state,
                    TaskState::Done(_) | TaskState::Failed(_)
                )
            {
                return self.finalize_task_cancelled(&task);
            }
            let state = task.borrow().state.clone();
            match state {
                TaskState::Done(v) => {
                    // M:N: helper 全局写入只落在 SharedMap，平行槽是本地快照；await 返回前覆盖刷新。
                    if self.mn_parallel && self.mn_primary {
                        self.overlay_script_globals_from_map();
                    }
                    return Ok(v);
                }
                TaskState::Failed(e) => {
                    // 任务失败时主循环已把任务内的完整调用栈（含 `task` 帧）
                    // 快照进 last_error_stack。重抛发生在主纤程，若照常再
                    // record 一次，就只剩 `<module>` 单帧、任务内的出错点消失。
                    if !self.last_error_stack.is_empty() {
                        self.keep_task_error_stack = true;
                    }
                    self.throw_value(e)?;
                    // 走到这里说明异常被 try/catch 接住，没有进入 uncaught 路径。
                    self.keep_task_error_stack = false;
                    return Ok(Value::None);
                }
                TaskState::Pending { .. } | TaskState::Suspended => {
                    if task.borrow().debug_paused || self.debug_break_requested {
                        return Ok(Value::None);
                    }
                    self.ensure_task_runnable(&task);
                    self.sync_wait_epoch = epoch;
                    self.wait_or_deadlock("no runnable tasks while awaiting")?;
                    if self.block_suspend || self.debug_break_requested {
                        return Ok(Value::None);
                    }
                }
                TaskState::Running => {
                    self.sync_wait_epoch = epoch;
                    self.wait_or_deadlock("no runnable tasks while awaiting")?;
                    if self.block_suspend || self.debug_break_requested {
                        return Ok(Value::None);
                    }
                }
            }
        }
    }

    /// 确保任务在就绪队列中（不阻塞等待完成）。
    pub(crate) fn ensure_task_runnable(&mut self, task: &Shared<TaskInner>) {
        if task.borrow().debug_paused {
            return;
        }
        // 任务可能正挂在同步原语上：从挂起表取出并立即入队，避免与后续 notify 重复唤醒。
        if self.mn.unpark_sync(task) {
            self.mn.remove_sleep(task);
            if self.mn_parallel {
                self.enqueue_task(task.clone());
            } else if !self.ready_tasks.iter().any(|t| Shared::ptr_eq(t, task)) {
                self.ready_tasks.push_back(task.clone());
            }
            return;
        }
        if self.mn.is_sleeping(task) {
            return;
        }
        let state = task.borrow().state.clone();
        if matches!(state, TaskState::Pending { .. } | TaskState::Suspended) {
            if self.mn_parallel {
                self.enqueue_task(task.clone());
            } else if !self.ready_tasks.iter().any(|t| Shared::ptr_eq(t, task)) {
                self.ready_tasks.push_back(task.clone());
            }
        }
    }

    pub(super) fn call_value_poll(
        &mut self,
        callee: Value,
        args: Vec<Value>,
        kwargs: DictMap,
    ) -> Result<InterpreterResult> {
        match callee {
            #[cfg(feature = "python")]
            Value::Python(object) => {
                let out = object.scheduled_call(self, args.clone(), kwargs.clone())?;
                if self.block_suspend {
                    self.block_suspend = false;
                    self.pending_poll_retry = Some((Value::Python(object), args, kwargs));
                    return self.complete_task_suspend();
                }
                Ok(InterpreterResult::Value(Some(out)))
            }
            Value::Function(f) => self.call_user_function_poll(f, args, kwargs),
            Value::Builtin(b) => {
                let out = b.call_with_keywords(self, &args, &kwargs)?;
                if self.block_suspend {
                    self.block_suspend = false;
                    self.pending_poll_retry = Some((Value::Builtin(b), args, kwargs));
                    return self.complete_task_suspend();
                }
                if self.nested_user_call_suspended {
                    return Ok(InterpreterResult::Suspended);
                }
                Ok(InterpreterResult::Value(Some(out)))
            }
            other => {
                let stop = self.user_call_frames.len();
                let result = self.call_value_ex(other, args, kwargs)?;
                if self.user_call_deferred {
                    match self.run_interpreter(Some(stop))? {
                        InterpreterResult::Value(v) => {
                            Ok(InterpreterResult::Value(Some(v.unwrap_or(Value::None))))
                        }
                        InterpreterResult::Suspended => Ok(InterpreterResult::Suspended),
                        InterpreterResult::DebugBreak => Ok(InterpreterResult::DebugBreak),
                        InterpreterResult::Yielded(v) => Ok(InterpreterResult::Yielded(v)),
                    }
                } else {
                    Ok(InterpreterResult::Value(Some(result)))
                }
            }
        }
    }

    pub(crate) fn channel_send(&mut self, ch: &Shared<ChannelInner>, value: Value) -> Result<()> {
        loop {
            let epoch = self.mn.state_epoch();
            let outcome = {
                let mut inner = ch.borrow_mut();
                inner.try_send(value.clone())
            };
            match outcome {
                Some(Ok(())) => {
                    self.mn.notify_all();
                    if ch.borrow().capacity == Some(0) {
                        loop {
                            let epoch = self.mn.state_epoch();
                            if ch.borrow().queue.is_empty() {
                                return Ok(());
                            }
                            self.sync_wait_epoch = epoch;
                            self.wait_or_deadlock("channel send blocked")?;
                            if self.block_suspend {
                                return Ok(());
                            }
                            if ch.borrow().queue.is_empty() {
                                return Ok(());
                            }
                        }
                    }
                    return Ok(());
                }
                Some(Err(())) => {
                    return Err(RuntimeError::msg(
                        "ChannelClosed: cannot send on closed channel",
                    ));
                }
                None => {
                    self.sync_wait_epoch = epoch;
                    self.wait_or_deadlock("channel send blocked")?;
                    if self.block_suspend {
                        return Ok(());
                    }
                }
            }
        }
    }

    /// 把超时秒参数（num，浮点/整数）转成绝对截止时刻；负数视作 0，超大值钳到安全上界。
    fn deadline_from_secs_arg(v: &Value) -> Result<std::time::Instant> {
        let secs = match v {
            Value::Num(n) => n.to_f64_checked()?,
            _ => return Err(RuntimeError::type_err("timeout expects num seconds")),
        };
        if !secs.is_finite() {
            return Err(RuntimeError::type_err(
                "timeout expects a finite number of seconds",
            ));
        }
        let secs = secs.clamp(0.0, crate::concurrency::MAX_TIMEOUT_SECS);
        let dur = std::time::Duration::from_secs_f64(secs);
        let now = std::time::Instant::now();
        Ok(now.checked_add(dur).unwrap_or(now))
    }

    pub(crate) fn channel_recv(&mut self, ch: &Shared<ChannelInner>) -> Result<Value> {
        loop {
            let epoch = self.mn.state_epoch();
            let outcome = {
                let mut inner = ch.borrow_mut();
                inner.try_recv()
            };
            match outcome {
                Some(Some(v)) => {
                    self.mn.notify_all();
                    return Ok(v);
                }
                Some(None) => return Ok(Value::None),
                None => {
                    self.sync_wait_epoch = epoch;
                    self.wait_or_deadlock("channel recv blocked")?;
                    if self.block_suspend {
                        return Ok(Value::None);
                    }
                }
            }
        }
    }

    /// `Channel.recv_timeout(secs)`：有数据立即返回；关闭返回 none；超时抛 `TimeoutError`。
    pub(crate) fn channel_recv_timeout(
        &mut self,
        ch: &Shared<ChannelInner>,
        secs: &Value,
    ) -> Result<Value> {
        let until = match self.sync_wait_resume {
            Some(SyncWaitResume::ChannelRecvTimeout { until }) => until,
            _ => Self::deadline_from_secs_arg(secs)?,
        };
        loop {
            let epoch = self.mn.state_epoch();
            let outcome = ch.borrow_mut().try_recv();
            match outcome {
                Some(Some(v)) => {
                    self.sync_wait_resume = None;
                    self.mn.notify_all();
                    return Ok(v);
                }
                Some(None) => {
                    self.sync_wait_resume = None;
                    return Ok(Value::None);
                }
                None => {
                    if std::time::Instant::now() >= until {
                        self.sync_wait_resume = None;
                        return Err(RuntimeError::timeout("timeout"));
                    }
                    self.sync_wait_epoch = epoch;
                    self.sync_wait_resume = Some(SyncWaitResume::ChannelRecvTimeout { until });
                    self.wait_or_deadlock("channel recv blocked")?;
                    if self.block_suspend {
                        return Ok(Value::None);
                    }
                }
            }
        }
    }

    /// `Channel.send_timeout(value, secs)`：发送成功返回；关闭通道报错；超时抛 `TimeoutError`。
    pub(crate) fn channel_send_timeout(
        &mut self,
        ch: &Shared<ChannelInner>,
        value: Value,
        secs: &Value,
    ) -> Result<()> {
        let (until, sent) = match self.sync_wait_resume {
            Some(SyncWaitResume::ChannelSendTimeout { until, sent }) => (until, sent),
            _ => (Self::deadline_from_secs_arg(secs)?, false),
        };
        loop {
            if !sent {
                let epoch = self.mn.state_epoch();
                let outcome = {
                    let mut inner = ch.borrow_mut();
                    inner.try_send(value.clone())
                };
                match outcome {
                    Some(Ok(())) => {
                        self.mn.notify_all();
                        if ch.borrow().capacity != Some(0) {
                            self.sync_wait_resume = None;
                            return Ok(());
                        }
                        // rendezvous：值已入队，等接收方取走（进入下方等待循环）。
                    }
                    Some(Err(())) => {
                        self.sync_wait_resume = None;
                        return Err(RuntimeError::msg(
                            "ChannelClosed: cannot send on closed channel",
                        ));
                    }
                    None => {
                        if std::time::Instant::now() >= until {
                            self.sync_wait_resume = None;
                            return Err(RuntimeError::timeout("timeout"));
                        }
                        self.sync_wait_epoch = epoch;
                        self.sync_wait_resume =
                            Some(SyncWaitResume::ChannelSendTimeout { until, sent: false });
                        self.wait_or_deadlock("channel send blocked")?;
                        if self.block_suspend {
                            return Ok(());
                        }
                        continue;
                    }
                }
            }
            // rendezvous 已入队：等接收方取走（队列变空）。
            loop {
                if ch.borrow().queue.is_empty() {
                    self.sync_wait_resume = None;
                    return Ok(());
                }
                if std::time::Instant::now() >= until {
                    self.sync_wait_resume = None;
                    return Err(RuntimeError::timeout("timeout"));
                }
                let epoch = self.mn.state_epoch();
                self.sync_wait_epoch = epoch;
                self.sync_wait_resume =
                    Some(SyncWaitResume::ChannelSendTimeout { until, sent: true });
                self.wait_or_deadlock("channel send blocked")?;
                if self.block_suspend {
                    return Ok(());
                }
            }
        }
    }

    pub(crate) fn mutex_lock(&mut self, m: &Shared<MutexInner>) -> Result<Value> {
        loop {
            let epoch = self.mn.state_epoch();
            {
                let mut inner = m.borrow_mut();
                if !inner.locked {
                    inner.locked = true;
                    return Ok(Value::MutexGuard(Shared::new(
                        crate::value::MutexGuardInner::new(m.clone(), Arc::downgrade(&self.mn)),
                    )));
                }
            }
            self.sync_wait_epoch = epoch;
            self.wait_or_deadlock("mutex lock blocked")?;
            if self.block_suspend {
                return Ok(Value::None);
            }
        }
    }

    pub(crate) fn rwmutex_read(&mut self, s: &Shared<crate::value::SyncInner>) -> Result<Value> {
        use crate::value::{SyncGuardInner, SyncInner};
        loop {
            let epoch = self.mn.state_epoch();
            {
                let mut inner = s.borrow_mut();
                if let SyncInner::RWMutex {
                    readers, writer, ..
                } = &mut *inner
                {
                    if !*writer {
                        *readers += 1;
                        return Ok(Value::SyncGuard(Shared::new(SyncGuardInner::Read {
                            mu: s.clone(),
                        })));
                    }
                } else {
                    return Err(RuntimeError::type_err("expected RWMutex"));
                }
            }
            self.sync_wait_epoch = epoch;
            self.wait_or_deadlock("RWMutex.read blocked")?;
            if self.block_suspend {
                return Ok(Value::None);
            }
        }
    }

    pub(crate) fn rwmutex_write(&mut self, s: &Shared<crate::value::SyncInner>) -> Result<Value> {
        use crate::value::{SyncGuardInner, SyncInner};
        loop {
            let epoch = self.mn.state_epoch();
            {
                let mut inner = s.borrow_mut();
                if let SyncInner::RWMutex {
                    readers, writer, ..
                } = &mut *inner
                {
                    if !*writer && *readers == 0 {
                        *writer = true;
                        return Ok(Value::SyncGuard(Shared::new(SyncGuardInner::Write {
                            mu: s.clone(),
                        })));
                    }
                } else {
                    return Err(RuntimeError::type_err("expected RWMutex"));
                }
            }
            self.sync_wait_epoch = epoch;
            self.wait_or_deadlock("RWMutex.write blocked")?;
            if self.block_suspend {
                return Ok(Value::None);
            }
        }
    }

    pub(crate) fn waitgroup_wait(&mut self, s: &Shared<crate::value::SyncInner>) -> Result<Value> {
        use crate::value::SyncInner;
        loop {
            let epoch = self.mn.state_epoch();
            {
                let inner = s.borrow();
                if let SyncInner::WaitGroup { count } = &*inner {
                    if *count == 0 {
                        return Ok(Value::None);
                    }
                } else {
                    return Err(RuntimeError::type_err("expected WaitGroup"));
                }
            }
            self.sync_wait_epoch = epoch;
            self.wait_or_deadlock("WaitGroup.wait blocked")?;
            if self.block_suspend {
                return Ok(Value::None);
            }
        }
    }

    pub(super) fn current_timeout_scopes(&self) -> Vec<Arc<crate::value::TimeoutScope>> {
        if let Some(ctx) = &self.task_ctx {
            ctx.task.borrow().timeouts.clone()
        } else {
            self.main_timeouts.clone()
        }
    }

    /// 当前等待令牌携带的截止时刻（`*_timeout` / sleep / 带超时的 Cond/Barrier）。
    pub(super) fn sync_wait_deadline(&self) -> Option<std::time::Instant> {
        match &self.sync_wait_resume {
            Some(
                SyncWaitResume::Sleep { until }
                | SyncWaitResume::ChannelRecvTimeout { until }
                | SyncWaitResume::ChannelSendTimeout { until, .. }
                | SyncWaitResume::SemaphoreTimeout { until },
            ) => Some(*until),
            Some(
                SyncWaitResume::Cond {
                    until: Some(until), ..
                }
                | SyncWaitResume::Barrier {
                    until: Some(until), ..
                },
            ) => Some(*until),
            _ => None,
        }
    }

    /// 当前纤程最近一个活跃超时作用域的截止时刻。
    pub(super) fn nearest_timeout_deadline(&self) -> Option<std::time::Instant> {
        let mut nearest: Option<std::time::Instant> = None;
        for scope in self.current_timeout_scopes() {
            if scope.is_active() {
                nearest = Some(nearest.map_or(scope.deadline, |n| n.min(scope.deadline)));
            }
        }
        nearest
    }

    /// 在超时作用域内创建的任务继承活跃作用域（弱登记，用于超时取消传播）。
    pub(super) fn inherit_timeout_scopes(&mut self, task: &Shared<TaskInner>) {
        let scopes: Vec<_> = self
            .current_timeout_scopes()
            .into_iter()
            .filter(|scope| scope.is_active())
            .collect();
        if scopes.is_empty() {
            return;
        }
        task.borrow_mut().timeouts.extend(scopes.iter().cloned());
        for scope in &scopes {
            scope.register_child(task);
        }
    }

    pub(super) fn cancel_timeout_children(&mut self, children: Vec<Shared<TaskInner>>) {
        let current = self.current_task_key();
        for child in children {
            if Self::task_ptr_key(&child) != current {
                self.cancel_task(&child);
            }
        }
    }

    /// 检查当前纤程的超时作用域：
    /// - 首次到期时级联取消作用域内子任务（`fired` 只触发一次）；
    /// - 返回 `true` 表示**当前纤程拥有**的作用域已到期（应抛 `TimeoutError`）；
    ///   若当前纤程只是继承作用域的子任务，则取消自身任务并返回 `false`
    ///   （由任务取消路径统一抛 `Cancelled`）。
    pub(super) fn fire_expired_timeout(&mut self) -> bool {
        let now = std::time::Instant::now();
        let current = self.current_task_key();
        let mut expired = Vec::new();
        for scope in self.current_timeout_scopes() {
            if scope.is_active() && now >= scope.deadline {
                expired.push(scope);
            }
        }
        if expired.is_empty() {
            return false;
        }
        let owner_expired = expired.iter().any(|scope| scope.owner == current);
        for scope in expired {
            if scope.mark_fired() {
                let children = scope.take_children();
                self.cancel_timeout_children(children);
            }
        }
        if !owner_expired && let Some(task) = self.task_ctx.as_ref().map(|ctx| ctx.task.clone()) {
            // 继承作用域的子任务：到期表现等同于任务被取消（`Cancelled`），
            // 但 `cancel_timeout_children` 会跳过当前任务，这里补上。
            self.cancel_task(&task);
        }
        owner_expired
    }

    pub(super) fn check_timeout(&mut self) -> Result<()> {
        let expired = self.fire_expired_timeout();
        if self
            .task_ctx
            .as_ref()
            .is_some_and(|ctx| ctx.task.borrow().should_abort_on_cancel())
        {
            return Err(RuntimeError::cancelled("task cancelled"));
        }
        if expired {
            return Err(RuntimeError::timeout("timeout"));
        }
        Ok(())
    }

    /// 安全点超时触发后的错误：子任务取消为 `Cancelled`，作用域拥有者为 `TimeoutError`。
    pub(crate) fn timeout_failure(&self) -> RuntimeError {
        if self
            .task_ctx
            .as_ref()
            .is_some_and(|ctx| ctx.task.borrow().should_abort_on_cancel())
        {
            RuntimeError::cancelled("task cancelled")
        } else {
            RuntimeError::timeout("timeout")
        }
    }

    pub(crate) fn timeout_enter(&mut self, s: &Shared<crate::value::SyncInner>) -> Result<Value> {
        use crate::value::{SyncInner, TimeoutScope};
        let deadline = match &*s.borrow() {
            SyncInner::TimeoutCtx { deadline, .. } => *deadline,
            _ => return Err(RuntimeError::type_err("expected TimeoutCtx")),
        };
        // 进入时已过期（如 0/负数秒或构造后拖延）：直接超时，不执行块体。
        if std::time::Instant::now() >= deadline {
            return Err(RuntimeError::timeout("timeout"));
        }
        let owner = self.current_task_key();
        let scope = Arc::new(TimeoutScope::new(deadline, owner));
        {
            let mut inner = s.borrow_mut();
            let SyncInner::TimeoutCtx { scopes, .. } = &mut *inner else {
                unreachable!()
            };
            scopes.push(scope.clone());
        }
        if let Some(ctx) = &self.task_ctx {
            ctx.task.borrow_mut().timeouts.push(scope);
        } else {
            self.main_timeouts.push(scope);
        }
        Ok(Value::Sync(s.clone()))
    }

    pub(crate) fn timeout_exit(
        &mut self,
        s: &Shared<crate::value::SyncInner>,
        had_exception: bool,
    ) -> Result<Value> {
        use crate::value::SyncInner;
        let scope = {
            let mut inner = s.borrow_mut();
            let SyncInner::TimeoutCtx { scopes, .. } = &mut *inner else {
                return Err(RuntimeError::type_err("expected TimeoutCtx"));
            };
            scopes.pop()
        };
        let Some(scope) = scope else {
            return Ok(Value::None);
        };
        // 正常退出先失活：子任务不再继承该截止时间；再弹出本纤程栈帧。
        scope.deactivate();
        if let Some(ctx) = &self.task_ctx {
            let mut inner = ctx.task.borrow_mut();
            if let Some(pos) = inner.timeouts.iter().rposition(|x| Arc::ptr_eq(x, &scope)) {
                inner.timeouts.remove(pos);
            }
        } else if let Some(pos) = self
            .main_timeouts
            .iter()
            .rposition(|x| Arc::ptr_eq(x, &scope))
        {
            self.main_timeouts.remove(pos);
        }
        // 块内没有任何可取消检查点、但退出时已过截止时间：在 __exit__ 补抛一次。
        let now = std::time::Instant::now();
        if !had_exception && now >= scope.deadline {
            if scope.mark_fired() {
                let children = scope.take_children();
                self.cancel_timeout_children(children);
            }
            scope.clear_children();
            return Err(RuntimeError::timeout("timeout"));
        }
        // 无论正常退出还是异常退出，作用域都不再持有子任务引用。
        scope.clear_children();
        Ok(Value::None)
    }

    pub(crate) fn taskgroup_run(
        &mut self,
        s: &Shared<crate::value::SyncInner>,
        callable: Value,
    ) -> Result<Value> {
        use crate::value::{SyncInner, TaskInner};
        // 必须在入队前挂上 task_group，避免 M:N 下竞态漏记 done。
        let mut pending = TaskInner::pending(callable, vec![]);
        pending.task_group = Some(s.clone());
        let task = Shared::new(pending);
        {
            let mut inner = s.borrow_mut();
            let SyncInner::TaskGroup {
                count,
                cancel_requested,
                tasks,
                ..
            } = &mut *inner
            else {
                return Err(RuntimeError::type_err("expected TaskGroup"));
            };
            *count = count.saturating_add(1);
            tasks.push(task.clone());
            if *cancel_requested {
                task.borrow_mut().request_cancel();
            }
        }
        self.inherit_timeout_scopes(&task);
        self.publish_script_globals();
        self.enqueue_new_task(task.clone());
        Ok(Value::Task(task))
    }

    pub(crate) fn taskgroup_cancel(&mut self, s: &Shared<crate::value::SyncInner>) {
        use crate::value::SyncInner;
        let tasks = {
            let mut inner = s.borrow_mut();
            let SyncInner::TaskGroup {
                cancel_requested,
                tasks,
                ..
            } = &mut *inner
            else {
                return;
            };
            *cancel_requested = true;
            tasks.clone()
        };
        for t in tasks {
            self.cancel_task(&t);
        }
    }

    pub(crate) fn taskgroup_wait(&mut self, s: &Shared<crate::value::SyncInner>) -> Result<Value> {
        use crate::value::SyncInner;
        loop {
            let epoch = self.mn.state_epoch();
            let first_error = {
                let mut inner = s.borrow_mut();
                let SyncInner::TaskGroup {
                    count, first_error, ..
                } = &mut *inner
                else {
                    return Err(RuntimeError::type_err("expected TaskGroup"));
                };
                if *count == 0 {
                    first_error.take()
                } else {
                    drop(inner);
                    self.sync_wait_epoch = epoch;
                    self.wait_or_deadlock("TaskGroup.wait blocked")?;
                    if self.block_suspend {
                        return Ok(Value::None);
                    }
                    continue;
                }
            };
            if let Some(err) = first_error {
                self.throw_value(err)?;
            }
            return Ok(Value::None);
        }
    }

    pub(super) fn taskgroup_notify_finished(
        &mut self,
        task: &Shared<crate::value::TaskInner>,
        failed: Option<Value>,
    ) {
        use crate::value::SyncInner;
        let Some(group) = task.borrow().task_group.clone() else {
            return;
        };
        // 只通知一次：清掉归属，避免重复 done。
        task.borrow_mut().task_group = None;
        let (hit_zero, cancel_siblings) = {
            let mut inner = group.borrow_mut();
            match &mut *inner {
                SyncInner::TaskGroup {
                    count,
                    first_error,
                    cancel_requested,
                    ..
                } => {
                    let mut cancel_siblings = false;
                    if let Some(err) = failed {
                        cancel_siblings =
                            Self::record_group_error(self, first_error, cancel_requested, err);
                    }
                    if *count > 0 {
                        *count -= 1;
                    }
                    (*count == 0, cancel_siblings)
                }
                _ => (false, false),
            }
        };
        if cancel_siblings {
            self.taskgroup_cancel(&group);
        }
        if hit_zero {
            self.mn.notify_all();
        }
    }

    /// TaskGroup 与 gather 共用的组错误规则：返回是否应取消其余兄弟任务。
    ///
    /// 组主动取消导致的 `Cancelled` 不记为组错误；非 `Cancelled` 的首错记为
    /// `first_error` 并触发取消；独立发生的 `Cancelled` 记为首错但不触发取消。
    pub(super) fn record_group_error(
        vm: &Vm,
        first_error: &mut Option<Value>,
        cancel_requested: &mut bool,
        err: Value,
    ) -> bool {
        let is_cancelled = exceptions::struct_is_a(vm, &err, "Cancelled");
        if is_cancelled {
            // 组主动取消时的 Cancelled 不记为组错误。
            if !*cancel_requested && first_error.is_none() {
                *first_error = Some(err);
            }
            false
        } else if first_error.is_none() {
            *first_error = Some(err);
            *cancel_requested = true;
            true
        } else {
            false
        }
    }

    /// R04：`std.async.gather(tasks)` — 结构化 fail-fast 汇合。
    ///
    /// 任一任务失败时取消其余未完成任务，等待它们全部收尾后重抛首个错误；
    /// 成功时按输入顺序返回结果列表。取消/错误规则与 `TaskGroup` 对齐，另外
    /// 独立 `Cancelled` 被记为首错时同样取消其余任务，避免 gather 永久等待。
    pub(crate) fn await_tasks_gather(&mut self, items: &[Value]) -> Result<Value> {
        let mut first_error: Option<Value> = None;
        let mut cancel_requested = false;
        loop {
            let epoch = self.mn.state_epoch();
            let mut any_open = false;
            for item in items {
                let Value::Task(task) = item else {
                    continue;
                };
                let state = task.borrow().state.clone();
                match state {
                    TaskState::Done(_) => {}
                    TaskState::Failed(e) => {
                        if first_error.is_none() {
                            let cancel_siblings = Self::record_group_error(
                                self,
                                &mut first_error,
                                &mut cancel_requested,
                                e,
                            );
                            let should_cancel =
                                cancel_siblings || (first_error.is_some() && !cancel_requested);
                            if should_cancel {
                                cancel_requested = true;
                                for other in items {
                                    if let Value::Task(t) = other {
                                        let finished = matches!(
                                            t.borrow().state,
                                            TaskState::Done(_) | TaskState::Failed(_)
                                        );
                                        if !finished {
                                            self.cancel_task(t);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    TaskState::Pending { .. } | TaskState::Suspended => {
                        any_open = true;
                        self.ensure_task_runnable(task);
                    }
                    TaskState::Running => any_open = true,
                }
            }
            if !any_open {
                break;
            }
            self.sync_wait_epoch = epoch;
            self.wait_or_deadlock("gather blocked")?;
            if self.block_suspend {
                return Ok(Value::None);
            }
        }
        if let Some(err) = first_error {
            self.throw_value(err)?;
            return Ok(Value::None);
        }
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            match item {
                Value::Task(task) => {
                    let state = task.borrow().state.clone();
                    match state {
                        TaskState::Done(v) => out.push(v),
                        TaskState::Failed(e) => {
                            self.throw_value(e)?;
                            return Ok(Value::None);
                        }
                        _ => {
                            return Err(RuntimeError::msg(
                                "gather: internal error, task did not finish",
                            ));
                        }
                    }
                }
                other => out.push(other.clone()),
            }
        }
        Ok(Value::List(Shared::new(out)))
    }

    /// R04：`std.async.join_all(tasks)` — 等待全部任务，按输入顺序返回
    /// `{ ok, value, error }` 结果对象列表（失败不抛出，`error` 为异常值）。
    pub(crate) fn await_tasks_join_all(&mut self, items: &[Value]) -> Result<Value> {
        loop {
            let epoch = self.mn.state_epoch();
            let mut any_open = false;
            for item in items {
                let Value::Task(task) = item else {
                    continue;
                };
                let state = task.borrow().state.clone();
                match state {
                    TaskState::Done(_) | TaskState::Failed(_) => {}
                    TaskState::Pending { .. } | TaskState::Suspended => {
                        any_open = true;
                        self.ensure_task_runnable(task);
                    }
                    TaskState::Running => any_open = true,
                }
            }
            if !any_open {
                break;
            }
            self.sync_wait_epoch = epoch;
            self.wait_or_deadlock("join_all blocked")?;
            if self.block_suspend {
                return Ok(Value::None);
            }
        }
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let mut d = DictMap::new();
            match item {
                Value::Task(task) => {
                    let state = task.borrow().state.clone();
                    match state {
                        TaskState::Done(v) => {
                            d.insert(ValueKey::Text("ok".into()), Value::Bool(true));
                            d.insert(ValueKey::Text("value".into()), v);
                            d.insert(ValueKey::Text("error".into()), Value::None);
                        }
                        TaskState::Failed(e) => {
                            d.insert(ValueKey::Text("ok".into()), Value::Bool(false));
                            d.insert(ValueKey::Text("value".into()), Value::None);
                            d.insert(ValueKey::Text("error".into()), e);
                        }
                        _ => {
                            return Err(RuntimeError::msg(
                                "join_all: internal error, task did not finish",
                            ));
                        }
                    }
                }
                other => {
                    d.insert(ValueKey::Text("ok".into()), Value::Bool(true));
                    d.insert(ValueKey::Text("value".into()), other.clone());
                    d.insert(ValueKey::Text("error".into()), Value::None);
                }
            }
            out.push(Value::Dict(Shared::new(d)));
        }
        Ok(Value::List(Shared::new(out)))
    }

    /// 请求协作式取消；已结束的任务不变。挂起/待运行任务会入队以便尽快以 `Cancelled` 收尾。
    pub(crate) fn cancel_task(&mut self, task: &Shared<TaskInner>) {
        let (should_enqueue, abort_sleep) = {
            let mut inner = task.borrow_mut();
            if matches!(inner.state, TaskState::Done(_) | TaskState::Failed(_)) {
                return;
            }
            inner.request_cancel();
            (
                matches!(
                    inner.state,
                    TaskState::Pending { .. } | TaskState::Suspended
                ),
                inner.should_abort_on_cancel(),
            )
        };
        if abort_sleep {
            let children = self.services().close_owner(Self::task_ptr_key(task));
            for child in children {
                if !Shared::ptr_eq(&child, task) {
                    self.cancel_task(&child);
                }
            }
            self.mn.remove_sleep(task);
        }
        if should_enqueue {
            self.ensure_task_runnable(task);
        }
        self.mn.notify_all();
    }

    pub(crate) fn current_cancel_flag(&self) -> Value {
        let signal = self.task_ctx.as_ref().map_or_else(
            || Arc::new(std::sync::atomic::AtomicBool::new(false)),
            |ctx| {
                let mut task = ctx.task.borrow_mut();
                let requested = task.cancelled;
                task.cancel_signal
                    .get_or_insert_with(|| Arc::new(std::sync::atomic::AtomicBool::new(requested)))
                    .clone()
            },
        );
        Value::Sync(Shared::new(crate::value::SyncInner::CancelFlag { signal }))
    }

    pub(crate) fn current_task_key(&self) -> usize {
        self.task_ctx
            .as_ref()
            .map_or(0, |ctx| Self::task_ptr_key(&ctx.task))
    }

    pub(crate) fn services(&self) -> &Arc<crate::runtime::services::Services> {
        &self.mn.services
    }

    pub(crate) fn callback_context(&self) -> crate::runtime::services::CallbackContext {
        crate::runtime::services::CallbackContext {
            in_ffi_callback: self.in_ffi_callback,
            caps: self.caps.clone(),
            package_id: self.current_package_id.clone(),
            package_root: self.package_root.clone(),
            import_base: self.import_base.clone(),
        }
    }

    pub(crate) fn replace_callback_context(
        &mut self,
        context: crate::runtime::services::CallbackContext,
    ) -> crate::runtime::services::CallbackContext {
        let saved = self.callback_context();
        self.in_ffi_callback = context.in_ffi_callback;
        self.caps = context.caps;
        self.current_package_id = context.package_id;
        self.package_root = context.package_root;
        self.import_base = context.import_base;
        saved
    }

    pub(crate) fn close_service(&mut self, service: &crate::runtime::services::Service) {
        for task in service.close() {
            self.cancel_task(&task);
        }
    }

    /// 若当前任务已取消或当前 `with_timeout` 作用域到期，返回 `Cancelled` 宿主错误。
    pub(crate) fn fail_if_current_task_cancelled(&mut self) -> Result<()> {
        self.fail_if_host_cancelled()?;
        let task_cancelled = self
            .task_ctx
            .as_ref()
            .is_some_and(|ctx| ctx.task.borrow().should_abort_on_cancel());
        if task_cancelled {
            return Err(RuntimeError::cancelled("task cancelled"));
        }
        self.check_timeout()
    }

    pub(crate) fn fail_if_host_cancelled(&self) -> Result<()> {
        if self
            .host_cancel
            .as_ref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
        {
            return Err(RuntimeError::cancelled("host cancelled"));
        }
        Ok(())
    }

    /// 将仍开放的任务以 `Cancelled` 失败收尾（用于 await 已 cancel 的任务）。
    pub(super) fn finalize_task_cancelled(&mut self, task: &Shared<TaskInner>) -> Result<Value> {
        let already = {
            let state = task.borrow().state.clone();
            match state {
                TaskState::Done(v) => Some(Ok(v)),
                TaskState::Failed(e) => Some(Err(e)),
                _ => None,
            }
        };
        match already {
            Some(Ok(v)) => return Ok(v),
            Some(Err(e)) => {
                self.throw_value(e)?;
                return Ok(Value::None);
            }
            None => {}
        }
        let exc = exceptions::make_exception(self, "Cancelled", "task cancelled")?;
        let _ = self.mn.unpark_sync(task);
        self.mn.remove_sleep(task);
        let discard_fiber = {
            let mut inner = task.borrow_mut();
            let suspended = matches!(inner.state, TaskState::Suspended);
            if !matches!(inner.state, TaskState::Done(_) | TaskState::Failed(_)) {
                inner.state = TaskState::Failed(exc.clone());
            }
            suspended
        };
        if discard_fiber {
            let _ = self.fiber_take(Self::task_ptr_key(task));
        }
        self.taskgroup_notify_finished(task, Some(exc.clone()));
        self.mn.notify_all();
        self.throw_value(exc)?;
        Ok(Value::None)
    }

    pub(crate) fn semaphore_acquire(
        &mut self,
        s: &Shared<crate::value::SyncInner>,
    ) -> Result<Value> {
        use crate::value::SyncInner;
        loop {
            let epoch = self.mn.state_epoch();
            {
                let mut inner = s.borrow_mut();
                if let SyncInner::Semaphore { permits } = &mut *inner {
                    if *permits > 0 {
                        *permits -= 1;
                        return Ok(Value::None);
                    }
                } else {
                    return Err(RuntimeError::type_err("expected Semaphore"));
                }
            }
            self.sync_wait_epoch = epoch;
            self.wait_or_deadlock("Semaphore.acquire blocked")?;
            if self.block_suspend {
                return Ok(Value::None);
            }
        }
    }

    /// `Semaphore.acquire_timeout(secs) -> bool`：true 取得许可，false 超时。
    pub(crate) fn semaphore_acquire_timeout(
        &mut self,
        s: &Shared<crate::value::SyncInner>,
        secs: &Value,
    ) -> Result<Value> {
        use crate::value::SyncInner;
        let until = match self.sync_wait_resume {
            Some(SyncWaitResume::SemaphoreTimeout { until }) => until,
            _ => Self::deadline_from_secs_arg(secs)?,
        };
        loop {
            let epoch = self.mn.state_epoch();
            {
                let mut inner = s.borrow_mut();
                if let SyncInner::Semaphore { permits } = &mut *inner {
                    if *permits > 0 {
                        *permits -= 1;
                        self.sync_wait_resume = None;
                        return Ok(Value::Bool(true));
                    }
                } else {
                    return Err(RuntimeError::type_err("expected Semaphore"));
                }
            }
            if std::time::Instant::now() >= until {
                self.sync_wait_resume = None;
                return Ok(Value::Bool(false));
            }
            self.sync_wait_epoch = epoch;
            self.sync_wait_resume = Some(SyncWaitResume::SemaphoreTimeout { until });
            self.wait_or_deadlock("Semaphore.acquire blocked")?;
            if self.block_suspend {
                return Ok(Value::None);
            }
        }
    }

    pub(crate) fn once_do(
        &mut self,
        s: &Shared<crate::value::SyncInner>,
        callable: Value,
    ) -> Result<Value> {
        use crate::value::{OncePhase, SyncInner};
        loop {
            let epoch = self.mn.state_epoch();
            {
                let inner = s.borrow();
                let SyncInner::Once { phase, value } = &*inner else {
                    return Err(RuntimeError::type_err("expected Once"));
                };
                match *phase {
                    OncePhase::Done => return Ok(value.clone()),
                    OncePhase::Running => {}
                    OncePhase::Idle => break,
                }
            }
            // 其它任务正在执行：等待 Done（或挂起重试本 Call）。
            self.sync_wait_epoch = epoch;
            self.wait_or_deadlock("Once.run blocked")?;
            if self.block_suspend {
                return Ok(Value::None);
            }
        }
        {
            let epoch = self.mn.state_epoch();
            let mut inner = s.borrow_mut();
            let SyncInner::Once { phase, value } = &mut *inner else {
                return Err(RuntimeError::type_err("expected Once"));
            };
            match *phase {
                OncePhase::Done => return Ok(value.clone()),
                OncePhase::Running => {
                    // 竞态下另一线程抢先：回环等待。
                    drop(inner);
                    self.sync_wait_epoch = epoch;
                    self.wait_or_deadlock("Once.run blocked")?;
                    if self.block_suspend {
                        return Ok(Value::None);
                    }
                    return self.once_do(s, callable);
                }
                OncePhase::Idle => {
                    *phase = OncePhase::Running;
                }
            }
        }
        let result = match self.call_value_poll(callable, vec![], DictMap::new()) {
            Ok(InterpreterResult::Value(v)) => v.unwrap_or(Value::None),
            Ok(InterpreterResult::Suspended) => {
                if let SyncInner::Once { phase, value } = &mut *s.borrow_mut() {
                    *phase = OncePhase::Idle;
                    *value = Value::None;
                }
                self.mn.notify_all();
                return Err(RuntimeError::msg(
                    "Once.run: callable suspended; use a non-suspending function",
                ));
            }
            Ok(InterpreterResult::DebugBreak) => {
                if let SyncInner::Once { phase, value } = &mut *s.borrow_mut() {
                    *phase = OncePhase::Idle;
                    *value = Value::None;
                }
                self.mn.notify_all();
                return Err(RuntimeError::msg("Once.run interrupted by debugger"));
            }
            Ok(InterpreterResult::Yielded(_)) => {
                if let SyncInner::Once { phase, value } = &mut *s.borrow_mut() {
                    *phase = OncePhase::Idle;
                    *value = Value::None;
                }
                self.mn.notify_all();
                return Err(RuntimeError::msg(
                    "Once.run: callable is a generator; pass a non-generator function",
                ));
            }
            Err(e) => {
                if let SyncInner::Once { phase, value } = &mut *s.borrow_mut() {
                    *phase = OncePhase::Idle;
                    *value = Value::None;
                }
                self.mn.notify_all();
                return Err(e);
            }
        };
        if let SyncInner::Once { phase, value } = &mut *s.borrow_mut() {
            *value = result.clone();
            *phase = OncePhase::Done;
        }
        self.mn.notify_all();
        Ok(result)
    }

    /// M:1：主纤程释放 barrier 后跑一轮就绪任务，让挂起方先从 `wait` 返回。
    #[inline]
    pub(super) fn yield_after_barrier_release(&mut self) -> Result<()> {
        if self.mn_parallel || self.task_ctx.is_some() {
            return Ok(());
        }
        self.scheduler_yield()
    }

    pub(crate) fn barrier_wait(&mut self, s: &Shared<crate::value::SyncInner>) -> Result<Value> {
        use crate::value::SyncInner;
        let id = s.as_ptr() as usize;
        let my_gen = if let Some(SyncWaitResume::Barrier {
            id: rid,
            generation,
            ..
        }) = self.sync_wait_resume
        {
            if rid == id {
                generation
            } else {
                self.sync_wait_resume = None;
                let mut inner = s.borrow_mut();
                let SyncInner::Barrier {
                    n,
                    waiting,
                    generation,
                } = &mut *inner
                else {
                    return Err(RuntimeError::type_err("expected Barrier"));
                };
                *waiting += 1;
                if *waiting as i64 >= *n {
                    *waiting = 0;
                    *generation = generation.wrapping_add(1);
                    drop(inner);
                    self.sync_wait_resume = None;
                    self.mn.notify_all();
                    // 主纤程作为最后一方释放时，须让出给已挂起的其它方，
                    // 否则对方 barrier 后代码（如写共享变量）可能永远跑不到。
                    self.yield_after_barrier_release()?;
                    return Ok(Value::None);
                }
                *generation
            }
        } else {
            let mut inner = s.borrow_mut();
            let SyncInner::Barrier {
                n,
                waiting,
                generation,
            } = &mut *inner
            else {
                return Err(RuntimeError::type_err("expected Barrier"));
            };
            *waiting += 1;
            if *waiting as i64 >= *n {
                *waiting = 0;
                *generation = generation.wrapping_add(1);
                drop(inner);
                self.sync_wait_resume = None;
                self.mn.notify_all();
                self.yield_after_barrier_release()?;
                return Ok(Value::None);
            }
            *generation
        };
        loop {
            let epoch = self.mn.state_epoch();
            {
                let inner = s.borrow();
                if let SyncInner::Barrier { generation, .. } = &*inner {
                    if *generation != my_gen {
                        self.sync_wait_resume = None;
                        return Ok(Value::None);
                    }
                } else {
                    return Err(RuntimeError::type_err("expected Barrier"));
                }
            }
            self.sync_wait_epoch = epoch;
            self.wait_or_deadlock("Barrier.wait blocked")?;
            if self.block_suspend {
                self.sync_wait_resume = Some(SyncWaitResume::Barrier {
                    id,
                    generation: my_gen,
                    until: None,
                });
                return Ok(Value::None);
            }
        }
    }

    /// `Barrier.wait_timeout(secs) -> bool`：true 通过（成为最后一方或代次推进），false 超时。
    /// 超时撤销本次登记、不推进 generation；其它方仍可继续等待/推进。
    pub(crate) fn barrier_wait_timeout(
        &mut self,
        s: &Shared<crate::value::SyncInner>,
        secs: &Value,
    ) -> Result<Value> {
        use crate::value::SyncInner;
        let id = s.as_ptr() as usize;
        let mut until = Self::deadline_from_secs_arg(secs)?;
        let mut registered = false;
        let mut my_gen = 0u64;
        if let Some(SyncWaitResume::Barrier {
            id: rid,
            generation,
            until: r_until,
        }) = self.sync_wait_resume
        {
            if rid == id {
                registered = true;
                my_gen = generation;
                if let Some(u) = r_until {
                    until = u;
                }
            } else {
                self.sync_wait_resume = None;
            }
        }
        if !registered {
            let mut inner = s.borrow_mut();
            let SyncInner::Barrier {
                n,
                waiting,
                generation,
            } = &mut *inner
            else {
                return Err(RuntimeError::type_err("expected Barrier"));
            };
            *waiting += 1;
            if *waiting as i64 >= *n {
                *waiting = 0;
                *generation = generation.wrapping_add(1);
                drop(inner);
                self.sync_wait_resume = None;
                self.mn.notify_all();
                self.yield_after_barrier_release()?;
                return Ok(Value::Bool(true));
            }
            my_gen = *generation;
        }
        loop {
            let epoch = self.mn.state_epoch();
            {
                let inner = s.borrow();
                if let SyncInner::Barrier { generation, .. } = &*inner {
                    if *generation != my_gen {
                        self.sync_wait_resume = None;
                        return Ok(Value::Bool(true));
                    }
                } else {
                    return Err(RuntimeError::type_err("expected Barrier"));
                }
            }
            if std::time::Instant::now() >= until {
                {
                    let mut inner = s.borrow_mut();
                    if let SyncInner::Barrier { waiting, .. } = &mut *inner {
                        *waiting = (*waiting).saturating_sub(1);
                    }
                }
                self.sync_wait_resume = None;
                return Ok(Value::Bool(false));
            }
            self.sync_wait_epoch = epoch;
            self.sync_wait_resume = Some(SyncWaitResume::Barrier {
                id,
                generation: my_gen,
                until: Some(until),
            });
            self.wait_or_deadlock("Barrier.wait blocked")?;
            if self.block_suspend {
                return Ok(Value::None);
            }
        }
    }

    pub(crate) fn cond_wait(
        &mut self,
        cond: &Shared<crate::value::SyncInner>,
        guard: &Shared<crate::value::MutexGuardInner>,
    ) -> Result<Value> {
        use crate::value::SyncInner;
        let id = cond.as_ptr() as usize;
        let resume_wait = matches!(
            self.sync_wait_resume,
            Some(SyncWaitResume::Cond { id: rid, .. }) if rid == id
        );
        let resume_relock = matches!(
            self.sync_wait_resume,
            Some(SyncWaitResume::CondRelock { id: rid, .. }) if rid == id
        );
        if resume_wait || resume_relock {
            self.sync_wait_resume = None;
        }
        if !resume_wait && !resume_relock {
            // 登记 waiter，释放锁
            {
                let mut inner = cond.borrow_mut();
                let SyncInner::Cond { waiters, .. } = &mut *inner else {
                    return Err(RuntimeError::type_err("expected Cond"));
                };
                *waiters += 1;
            }
            guard.borrow().release();
            // 释放锁可能唤醒阻塞在 mutex 上的任务。
            self.mn.notify_all();
        }

        // CondRelock：信号已消耗，直接重新加锁。
        if !resume_relock {
            // 等待信号
            loop {
                let epoch = self.mn.state_epoch();
                let got = {
                    let mut inner = cond.borrow_mut();
                    let SyncInner::Cond { signals, waiters } = &mut *inner else {
                        return Err(RuntimeError::type_err("expected Cond"));
                    };
                    if *signals > 0 {
                        *signals -= 1;
                        *waiters -= 1;
                        true
                    } else {
                        false
                    }
                };
                if got {
                    break;
                }
                self.sync_wait_epoch = epoch;
                match self.wait_or_deadlock("Cond.wait blocked") {
                    Ok(()) => {
                        if self.block_suspend {
                            // 保持 waiter 登记；恢复后跳过再次 +1 / unlock。
                            self.sync_wait_resume = Some(SyncWaitResume::Cond { id, until: None });
                            return Ok(Value::None);
                        }
                    }
                    Err(e) => {
                        if let SyncInner::Cond { waiters, .. } = &mut *cond.borrow_mut() {
                            *waiters = (*waiters).saturating_sub(1);
                        }
                        self.sync_wait_resume = None;
                        return Err(e);
                    }
                }
            }
        }

        // 重新加锁并复活当前守卫（勿新建 Guard 再立刻 Drop，否则会再次 unlock）。
        loop {
            let epoch = self.mn.state_epoch();
            {
                let mutex = guard.borrow().mutex();
                let mut inner = mutex.borrow_mut();
                if !inner.locked {
                    inner.locked = true;
                    drop(inner);
                    guard.borrow().clear_released();
                    self.sync_wait_resume = None;
                    break;
                }
            }
            self.sync_wait_epoch = epoch;
            self.wait_or_deadlock("mutex lock blocked")?;
            if self.block_suspend {
                self.sync_wait_resume = Some(SyncWaitResume::CondRelock { id, woken: true });
                return Ok(Value::None);
            }
        }
        Ok(Value::None)
    }

    /// `Cond.wait_timeout(guard, secs) -> bool`：true = 被 signal/broadcast 唤醒，
    /// false = 超时；两种返回都已在返回前重新持有锁。
    pub(crate) fn cond_wait_timeout(
        &mut self,
        cond: &Shared<crate::value::SyncInner>,
        guard: &Shared<crate::value::MutexGuardInner>,
        secs: &Value,
    ) -> Result<Value> {
        use crate::value::SyncInner;
        let id = cond.as_ptr() as usize;
        let mut until = Self::deadline_from_secs_arg(secs)?;
        let mut resume_wait = false;
        let mut resume_relock = false;
        let mut woken = false;
        match &self.sync_wait_resume {
            Some(SyncWaitResume::Cond {
                id: rid,
                until: Some(u),
            }) if *rid == id => {
                until = *u;
                resume_wait = true;
            }
            Some(SyncWaitResume::CondRelock { id: rid, woken: w }) if *rid == id => {
                resume_relock = true;
                woken = *w;
            }
            _ => {}
        }
        if resume_wait || resume_relock {
            self.sync_wait_resume = None;
        }
        if !resume_wait && !resume_relock {
            // 登记 waiter，释放锁
            {
                let mut inner = cond.borrow_mut();
                let SyncInner::Cond { waiters, .. } = &mut *inner else {
                    return Err(RuntimeError::type_err("expected Cond"));
                };
                *waiters += 1;
            }
            guard.borrow().release();
            self.mn.notify_all();
        }

        // CondRelock：信号已消耗或已超时，直接重新加锁。
        if !resume_relock {
            loop {
                let epoch = self.mn.state_epoch();
                let got = {
                    let mut inner = cond.borrow_mut();
                    let SyncInner::Cond { signals, waiters } = &mut *inner else {
                        return Err(RuntimeError::type_err("expected Cond"));
                    };
                    if *signals > 0 {
                        *signals -= 1;
                        *waiters -= 1;
                        true
                    } else {
                        false
                    }
                };
                if got {
                    woken = true;
                    break;
                }
                if std::time::Instant::now() >= until {
                    if let SyncInner::Cond { waiters, .. } = &mut *cond.borrow_mut() {
                        *waiters = (*waiters).saturating_sub(1);
                    }
                    woken = false;
                    break;
                }
                self.sync_wait_epoch = epoch;
                self.sync_wait_resume = Some(SyncWaitResume::Cond {
                    id,
                    until: Some(until),
                });
                match self.wait_or_deadlock("Cond.wait blocked") {
                    Ok(()) => {
                        if self.block_suspend {
                            // 保持 waiter 登记与等待令牌；恢复后跳过再次 +1 / unlock。
                            return Ok(Value::None);
                        }
                    }
                    Err(e) => {
                        if let SyncInner::Cond { waiters, .. } = &mut *cond.borrow_mut() {
                            *waiters = (*waiters).saturating_sub(1);
                        }
                        self.sync_wait_resume = None;
                        return Err(e);
                    }
                }
            }
            // 进入重新加锁阶段：不再携带等待截止时刻。
            self.sync_wait_resume = None;
        }

        // 重新加锁并复活当前守卫（勿新建 Guard 再立刻 Drop，否则会再次 unlock）。
        loop {
            let epoch = self.mn.state_epoch();
            {
                let mutex = guard.borrow().mutex();
                let mut inner = mutex.borrow_mut();
                if !inner.locked {
                    inner.locked = true;
                    drop(inner);
                    guard.borrow().clear_released();
                    self.sync_wait_resume = None;
                    break;
                }
            }
            self.sync_wait_epoch = epoch;
            self.wait_or_deadlock("mutex lock blocked")?;
            if self.block_suspend {
                self.sync_wait_resume = Some(SyncWaitResume::CondRelock { id, woken });
                return Ok(Value::None);
            }
        }
        Ok(Value::Bool(woken))
    }
}
