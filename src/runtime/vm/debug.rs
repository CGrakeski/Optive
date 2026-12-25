//! 调试查询、暂停帧 locals/globals 与 eval 快照。

use super::*;

impl Vm {
    pub(crate) fn snapshot_for_eval(&self) -> EvalSnapshot {
        EvalSnapshot {
            globals: self.globals.clone(),
            locals_stack: self.locals_stack.clone(),
            name_to_slot: self.name_to_slot.clone(),
            local_consts: self.local_consts.clone(),
            code: self.code.clone(),
            hot_ops: self.hot_ops.clone(),
            hot_args: self.hot_args.clone(),
            active_line_map: self.active_line_map.clone(),
            active_column_map: self.active_column_map.clone(),
            pc: self.pc,
            stack: self.stack.get(..self.stack_sp).unwrap_or(&[]).to_vec(),
            functions: self.functions.snapshot_map(),
            macros: self.macros.snapshot_map(),
            struct_defs: self.struct_defs.snapshot_map(),
            enum_defs: self.enum_defs.snapshot_map(),
            variant_defs: self.variant_defs.snapshot_map(),
            script_global_names: self.script_global_names.clone(),
            script_globals: self.script_globals.clone(),
            script_frame_slots: self.script_frame_slots,
            script_local_to_global: self.script_local_to_global.clone(),
            lw_slots: self.lw_slots.clone(),
            lw_bases: self.lw_bases.clone(),
            lw_bases_sp: self.lw_bases_sp,
            lw_sp: self.lw_sp,
            lw_base: self.lw_base,
            lw_depth: self.lw_depth,
        }
    }

    pub(crate) fn restore_eval_snapshot(&mut self, snap: EvalSnapshot) {
        self.globals = snap.globals;
        self.locals_stack = snap.locals_stack;
        self.name_to_slot = snap.name_to_slot;
        self.local_consts = snap.local_consts;
        self.code = snap.code;
        self.hot_ops = snap.hot_ops;
        self.hot_args = snap.hot_args;
        self.active_line_map = snap.active_line_map;
        self.active_column_map = snap.active_column_map;
        self.pc = snap.pc;
        self.stack = snap.stack;
        self.stack_sp = self.stack.len();
        self.functions.replace_with(snap.functions);
        self.macros.replace_with(snap.macros);
        self.struct_defs.replace_with(snap.struct_defs);
        self.enum_defs.replace_with(snap.enum_defs);
        self.variant_defs.replace_with(snap.variant_defs);
        self.script_global_names = snap.script_global_names;
        self.script_globals = snap.script_globals;
        self.rebuild_script_global_index();
        self.script_frame_slots = snap.script_frame_slots;
        self.script_local_to_global = snap.script_local_to_global;
        self.lw_slots = snap.lw_slots;
        self.lw_bases = snap.lw_bases;
        self.lw_bases_sp = snap.lw_bases_sp;
        self.lw_sp = snap.lw_sp;
        self.lw_base = snap.lw_base;
        self.lw_depth = snap.lw_depth;
    }

    pub fn debug_store_local(&mut self, name: &str, value: Value) -> bool {
        for i in (0..self.name_to_slot.len()).rev() {
            if let Some(map) = &self.name_to_slot[i] {
                if let Some(&slot) = map.get(name) {
                    if let Some(locals) = self.locals_stack.get_mut(i) {
                        if slot < locals.len() {
                            match &locals[slot] {
                                Value::Cell(c) => {
                                    *c.borrow_mut() = value;
                                }
                                _ => locals[slot] = value,
                            }
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    pub fn debug_list_globals(&self) -> Vec<(String, Value)> {
        let unwrap = |v: &Value| match v {
            Value::Cell(c) => c.borrow().clone(),
            other => other.clone(),
        };
        let mut out = Vec::new();
        let mut seen = FxHashSet::default();
        for (idx, name) in self.script_global_names.iter().enumerate() {
            if name.is_empty() {
                continue;
            }
            if let Some(v) = self.script_globals.get(idx) {
                // `del` 清掉 map 键并把槽写成 none：调试器不应再列出该名。
                if matches!(v, Value::None) && !self.globals.contains_key(name.as_str()) {
                    continue;
                }
                seen.insert(name.clone());
                out.push((name.clone(), unwrap(v)));
            }
        }
        for &(local, global) in &self.script_local_to_global {
            let Some(name) = self.script_global_names.get(global) else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            if let Some(sv) = self.script_fast_slot(local) {
                let val = sv.copy_imm().into_value();
                if let Some(slot) = out.iter_mut().find(|(n, _)| n == name) {
                    slot.1 = val;
                } else {
                    seen.insert(name.clone());
                    out.push((name.clone(), val));
                }
            }
        }
        let mut rest = self.globals.keys();
        rest.retain(|k| !seen.contains(k));
        rest.sort();
        for k in rest {
            if let Some(v) = self.globals.get(&k) {
                out.push((k, unwrap(&v)));
            }
        }
        out
    }

    pub fn debug_list_locals(&self) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        // 1) 当前函数的快局部（含形参）——从 BindFast 指令与 params 重建名字→槽
        if let Some(func) = self.func_stack.last() {
            let mut map: FxHashMap<String, usize> = FxHashMap::default();
            for (i, p) in func.params.iter().enumerate() {
                map.entry(p.name.clone()).or_insert(i);
            }
            for ins in func.body.iter() {
                if let crate::opcode::Instruction::BindFast { slot, name, .. } = ins {
                    map.entry(name.clone()).or_insert(*slot);
                }
            }
            if let Some(locals) = self.locals_stack.last() {
                let mut pairs: Vec<_> = map.iter().collect();
                pairs.sort_by(|a, b| a.0.cmp(b.0));
                for (name, &slot) in pairs {
                    if let Some(v) = locals.get(slot) {
                        let val = match v {
                            Value::Cell(c) => c.borrow().clone(),
                            other => other.clone(),
                        };
                        out.push((name.clone(), val));
                    }
                }
            }
        }
        // 2) 仍可见的 name-mapped 词法作用域
        for i in (0..self.name_to_slot.len()).rev() {
            if let Some(map) = &self.name_to_slot[i] {
                let mut pairs: Vec<_> = map.iter().collect();
                pairs.sort_by(|a, b| a.0.cmp(b.0));
                for (name, &slot) in pairs {
                    if let Some(locals) = self.locals_stack.get(i) {
                        if let Some(v) = locals.get(slot) {
                            let val = match v {
                                Value::Cell(c) => c.borrow().clone(),
                                other => other.clone(),
                            };
                            if !out.iter().any(|(n, _)| n == name) {
                                out.push((name.clone(), val));
                            }
                        }
                    }
                }
            }
        }
        out
    }

    /// 当前函数可见的局部名（快局部 + name-mapped 作用域），供 eval 绑定注入用。
    pub(crate) fn debug_visible_local_names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        let mut seen: FxHashSet<String> = FxHashSet::default();
        if let Some(func) = self.func_stack.last() {
            for p in &func.params {
                if seen.insert(p.name.clone()) {
                    names.push(p.name.clone());
                }
            }
            for ins in func.body.iter() {
                if let crate::opcode::Instruction::BindFast { name, .. } = ins {
                    if seen.insert(name.clone()) {
                        names.push(name.clone());
                    }
                }
            }
        }
        for i in (0..self.name_to_slot.len()).rev() {
            if let Some(map) = &self.name_to_slot[i] {
                for name in map.keys() {
                    if seen.insert(name.clone()) {
                        names.push(name.clone());
                    }
                }
            }
        }
        names
    }

    /// 调试器求值用：按名取值，快局部 → 词法作用域 → 全局。
    pub(crate) fn debug_load_name(&self, name: &str) -> Result<Value> {
        if let Some(func) = self.func_stack.last() {
            let mut slot: Option<usize> = None;
            for (i, p) in func.params.iter().enumerate() {
                if p.name == name {
                    slot = Some(i);
                    break;
                }
            }
            if slot.is_none() {
                for ins in func.body.iter() {
                    if let crate::opcode::Instruction::BindFast {
                        slot: s, name: n, ..
                    } = ins
                    {
                        if n == name {
                            slot = Some(*s);
                            break;
                        }
                    }
                }
            }
            if let Some(s) = slot {
                if let Some(locals) = self.locals_stack.last() {
                    if let Some(v) = locals.get(s) {
                        return Ok(match v {
                            Value::Cell(c) => c.borrow().clone(),
                            other => other.clone(),
                        });
                    }
                }
            }
        }
        self.load_name(name)
    }

    /// Read a binding without stripping its shared lexical cell.
    pub(super) fn eval_binding(&self, name: &str) -> Result<Value> {
        if let Some(func) = self.func_stack.last() {
            let slot = func.params.iter().position(|p| p.name == name).or_else(|| {
                func.body.iter().find_map(|ins| match ins {
                    Instruction::BindFast {
                        slot, name: bound, ..
                    } if bound == name => Some(*slot),
                    _ => None,
                })
            });
            if let Some(value) =
                slot.and_then(|slot| self.locals_stack.last().and_then(|locals| locals.get(slot)))
            {
                return Ok(value.clone());
            }
        }
        self.get_binding(name).or_else(|_| self.load_name(name))
    }

    pub(super) fn eval_environment(&self) -> Option<Arc<crate::opcode::ModuleGlobalEnv>> {
        self.annotation_bind_env.clone().or_else(|| {
            self.user_call_frames
                .iter()
                .rev()
                .find_map(|frame| frame.func.module_env.clone())
        })
    }

    pub(crate) fn eval_local_bindings(
        &mut self,
        required: Option<&std::collections::HashSet<String>>,
    ) -> HashMap<String, Value> {
        let mut captured = HashMap::new();
        for name in self.debug_visible_local_names() {
            if required.is_some_and(|names| !names.contains(&name)) {
                continue;
            }
            // 运行期 name map 定位（覆盖 NewVar 等动态绑定的名字）：
            // 把值换成 Cell 写回原槽，eval 内的赋值经 Cell 透传给调用者。
            let mut mapped: Option<(usize, usize)> = None;
            for (fi, entry) in self.name_to_slot.iter().enumerate().rev() {
                if let Some(map) = entry {
                    if let Some(&slot) = map.get(name.as_str()) {
                        if self
                            .locals_stack
                            .get(fi)
                            .is_some_and(|frame| slot < frame.len())
                        {
                            mapped = Some((fi, slot));
                        }
                        break;
                    }
                }
            }
            if let Some((fi, slot)) = mapped {
                let value = self.locals_stack[fi][slot].clone();
                let shared = if matches!(value, Value::Cell(_)) {
                    value
                } else {
                    let cell = Shared::new(value);
                    self.gc.track_cell(&cell);
                    Value::Cell(cell)
                };
                self.locals_stack[fi][slot] = shared.clone();
                captured.insert(name, shared);
                continue;
            }
            let slot = self.func_stack.last().and_then(|func| {
                func.params.iter().position(|p| p.name == name).or_else(|| {
                    func.body.iter().find_map(|ins| match ins {
                        Instruction::BindFast {
                            slot, name: bound, ..
                        } if *bound == name => Some(*slot),
                        _ => None,
                    })
                })
            });
            if let Some(slot) = slot {
                // 轻量帧：调用者的局部在 lw_slots 而非 locals_stack。
                // 把值换成 Cell 写回 lw 槽，eval 内的赋值经 Cell 透传给调用者。
                if self.lw_depth != 0 {
                    let idx = self.lw_base + slot;
                    if idx < self.lw_sp {
                        let value = match &self.lw_slots[idx] {
                            StackVal::Empty => Value::None,
                            other => other.to_value(),
                        };
                        let shared = if matches!(value, Value::Cell(_)) {
                            value
                        } else {
                            let cell = Shared::new(value);
                            self.gc.track_cell(&cell);
                            Value::Cell(cell)
                        };
                        self.lw_slots[idx] = StackVal::from_value(shared.clone());
                        captured.insert(name, shared);
                        continue;
                    }
                }
                if let Some(value) = self
                    .locals_stack
                    .last()
                    .and_then(|frame| frame.get(slot))
                    .cloned()
                {
                    let shared = if matches!(value, Value::Cell(_)) {
                        value
                    } else {
                        let cell = Shared::new(value);
                        self.gc.track_cell(&cell);
                        Value::Cell(cell)
                    };
                    if let Some(frame) = self.locals_stack.last_mut() {
                        frame[slot] = shared.clone();
                    }
                    captured.insert(name, shared);
                    continue;
                }
            }
            if let Ok(value) = self.eval_binding(&name) {
                captured.insert(name, value);
            }
        }
        captured
    }

    /// Compile and synchronously execute in an ordinary user-function frame.
    /// Macro parameters override caller bindings only when explicitly supplied
    /// by quote-with, while normal globals retain their module lookup rules.
    pub(crate) fn eval_runtime_block(
        &mut self,
        body: &crate::ast::Block,
        bindings: HashMap<String, Value>,
    ) -> Result<Value> {
        self.flush_script_fast_locals();
        self.flush_script_globals_to_map();
        let (mut captured, environment) = if let Some(scope) = self.macro_eval_scopes.last() {
            (scope.bindings.clone(), scope.environment.clone())
        } else {
            let names = crate::free_vars::free_vars_in_block(body, &Default::default())
                .into_iter()
                .collect();
            (
                self.eval_local_bindings(Some(&names)),
                self.eval_environment(),
            )
        };
        captured.extend(bindings);
        let (mut func, definitions) =
            crate::codegen::Generator::compile_runtime_block(body, captured, environment.as_ref())?;
        func.source = self.current_source.clone();
        func.source_file.clone_from(&self.source_file);
        self.functions.extend(definitions.functions);
        self.macros.extend(definitions.macros);
        self.struct_defs.extend(definitions.struct_defs);
        self.enum_defs.extend(definitions.enum_defs);
        self.variant_defs.extend(definitions.variant_defs);
        self.protocols.extend(definitions.protocols);
        self.overload_tables.extend(definitions.overload_tables);
        self.call_user_function(Arc::new(func), Vec::new())
    }

    /// Evaluate using the full language compiler; there is no AST interpreter.
    pub fn eval_expr(&mut self, expr: &crate::ast::Expr) -> Result<Value> {
        let body = vec![crate::ast::LocatedStmt {
            line: expr.loc.line,
            column: expr.loc.column,
            stmt: crate::ast::Stmt::Return(Some(expr.clone())),
        }];
        self.eval_runtime_block(&body, HashMap::new())
    }

    /// 调试器求值：把 `bindings` 作为词法局部注入，跑 snippet，再恢复。
    pub(crate) fn eval_debug_snippet(
        &mut self,
        bindings: &[String],
        program: crate::opcode::CompiledProgram,
        instruction_budget: usize,
    ) -> Result<Value> {
        let saved = self.snapshot_for_eval();
        let dbg = self.debug.take();
        let saved_eval_budget = self.debug_eval_budget.replace(instruction_budget.max(1));

        // 取每个绑定名的当前值（必须在隔离调用栈之前，否则 func_stack 为空）。
        let values: Vec<Value> = bindings
            .iter()
            .map(|n| self.debug_load_name(n).unwrap_or(Value::None))
            .collect();

        // 隔离暂停函数的调用栈：snippet 的 Ret 不能弹掉原程序的 user_call_frames / func_stack。
        let saved_user_frames = std::mem::take(&mut self.user_call_frames);
        let saved_func_stack = std::mem::take(&mut self.func_stack);
        let saved_func_frames = std::mem::take(&mut self.func_frames);
        let saved_try = std::mem::take(&mut self.try_stack);
        let saved_iters = std::mem::take(&mut self.iterators);
        let saved_call_deferred = self.user_call_deferred;
        self.user_call_deferred = false;

        let result = (|| -> Result<Value> {
            self.functions.extend(program.functions.clone());
            self.macros.extend(program.macros.clone());
            self.struct_defs.extend(program.struct_defs.clone());
            self.enum_defs.extend(program.enum_defs.clone());
            self.variant_defs.extend(program.variant_defs.clone());
            // 顶层热 Store 可能只写 script_globals；先刷到 SharedMap，再按 snippet
            // 的 global_names 重建槽，否则条件/日志断点求值会读到 none。
            self.flush_script_globals_to_map();
            self.script_frame_slots = program.script_frame_slots;
            self.script_local_to_global = program.script_local_to_global.clone();
            self.init_script_globals(program.global_names.clone());
            self.prepare_script_fast_frame();
            self.code = Arc::new(program.code);
            self.hot_ops = program.hot.ops.clone();
            self.hot_args = program.hot.args.clone();
            self.active_line_map = Arc::new(program.line_map.clone());
            self.active_column_map = Arc::new(program.column_map.clone());
            self.pc = 0;
            self.op_clear();

            // 推入绑定作用域，让 snippet 能按名引用这些局部。
            self.enter_scope();
            let frame = self.locals_stack.len() - 1;
            let locals = self.locals_stack.last_mut().unwrap();
            locals.resize(bindings.len(), Value::None);
            for (i, v) in values.iter().enumerate() {
                locals[i] = v.clone();
            }
            if !bindings.is_empty() {
                let map = self.scope_name_map_mut(frame);
                for (i, name) in bindings.iter().enumerate() {
                    map.insert(name.clone(), i);
                }
            }

            let run_res = self.run_interpreter(None);
            let top = self.stack_top();
            self.leave_scope();
            run_res?;
            Ok(top)
        })();

        self.restore_eval_snapshot(saved);
        // 恢复隔离的调用栈
        self.user_call_frames = saved_user_frames;
        self.func_stack = saved_func_stack;
        self.func_frames = saved_func_frames;
        self.try_stack = saved_try;
        self.iterators = saved_iters;
        self.user_call_deferred = saved_call_deferred;
        self.debug = dbg;
        self.debug_active = self.debug.is_some();
        self.debug_eval_budget = saved_eval_budget;
        result
    }

    /// 调试器 attach 时调用：强制热循环退出，使下一次进入重新评估 `debug_active`。
    /// 主纤程用 `pending_main_yield`（由 `HotFlow::Cont` 消费），任务内用 `pending_suspend`。
    pub(crate) const fn force_debug_recheck(&mut self) {
        if self.task_ctx.is_some() {
            self.pending_suspend = true;
        } else {
            self.pending_main_yield = true;
        }
    }
}
