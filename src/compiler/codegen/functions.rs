//! 函数、宏、泛型模板/特化、返回清理与 AST 物化。

use super::*;

impl Generator {
    fn fresh_subprogram(&self) -> CompiledProgram {
        let mut program = CompiledProgram::new();
        program.struct_defs.clone_from(&self.program.struct_defs);
        program.enum_defs.clone_from(&self.program.enum_defs);
        program.variant_defs.clone_from(&self.program.variant_defs);
        program.protocols.clone_from(&self.program.protocols);
        program
            .generic_functions
            .clone_from(&self.program.generic_functions);
        program
    }

    fn specialization_key(name: &str, type_args: &[Value]) -> String {
        format!(
            "{name}${}",
            type_args
                .iter()
                .map(type_value_display)
                .collect::<Vec<_>>()
                .join(",")
        )
    }

    pub(super) fn instantiate_generic(
        &mut self,
        name: &str,
        type_args: Vec<Value>,
    ) -> Result<Arc<FunctionObject>> {
        let template = self
            .program
            .generic_functions
            .get(name)
            .cloned()
            .ok_or_else(|| RuntimeError::msg(format!("unknown generic function `{name}`")))?;
        let ctx = TypeCheckContext::from_program(&self.program);
        let func = Self::specialize_generic_template(
            &template,
            &type_args,
            &ctx,
            &mut self.program.functions,
        )?;
        Ok(func)
    }

    /// 运行时 / REPL：由模板与类型实参生成单态函数（写入 `cache`）。
    pub fn specialize_generic_template(
        template: &GenericFunctionTemplate,
        type_args: &[Value],
        ctx: &TypeCheckContext,
        cache: &mut HashMap<String, Arc<FunctionObject>>,
    ) -> Result<Arc<FunctionObject>> {
        if type_args.len() != template.type_params.len() {
            return Err(RuntimeError::type_err(format!(
                "generic function `{}` expects {} type argument(s), got {}",
                template.name,
                template.type_params.len(),
                type_args.len()
            )));
        }
        let key = Self::specialization_key(&template.name, type_args);
        if let Some(existing) = cache.get(&key) {
            return Ok(existing.clone());
        }
        for (i, (_tp_name, bound)) in template.type_params.iter().enumerate() {
            if let Some(b) = bound {
                protocol::check_type_bound_ctx(ctx, &type_args[i], b)?;
            }
        }
        let subs = monomorph::type_substitution_map(&template.type_params, type_args);
        let type_names = monomorph::type_name_map(&template.type_params, type_args);
        let params: Vec<FuncParam> = template
            .params
            .iter()
            .map(|p| monomorph::substitute_func_param(p, &subs, &type_names))
            .collect();
        let body = monomorph::substitute_block(&template.body, &type_names);
        let return_type = template
            .return_type
            .as_ref()
            .map(|t| monomorph::substitute_type_expr(t, &subs));
        let return_wrapper = template
            .return_wrapper
            .as_ref()
            .map(|e| monomorph::substitute_expr(e, &type_names));
        Self::specialize_generic_template_in(
            Self::new(),
            template,
            ctx,
            cache,
            key,
            params,
            body,
            return_type,
            return_wrapper,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn specialize_generic_template_in(
        mut gen: Self,
        template: &GenericFunctionTemplate,
        ctx: &TypeCheckContext,
        cache: &mut HashMap<String, Arc<FunctionObject>>,
        key: String,
        params: Vec<FuncParam>,
        body: crate::ast::Block,
        return_type: Option<Expr>,
        return_wrapper: Option<Expr>,
    ) -> Result<Arc<FunctionObject>> {
        gen.program.struct_defs.clone_from(&ctx.struct_defs);
        gen.program.protocols.clone_from(&ctx.protocols);
        gen.program.functions.clone_from(cache);
        let func = gen.compile_function(
            &key,
            &params,
            &body,
            CompileFnExtras {
                return_type: return_type.as_ref(),
                return_strong: template.return_strong,
                return_wrapper,
                captured_names: HashSet::new(),
                is_generator: template.is_generator,
                display_name: template.display_name.clone(),
            },
        )?;
        let mut func = func;
        if func.source.is_none() {
            func.source = template.source.clone();
            func.source_file = template.source_file.clone();
        }
        let func = Arc::new(func);
        cache.insert(key, func.clone());
        Ok(func)
    }

    pub(super) fn try_emit_generic_call(
        &mut self,
        callee: &Expr,
        args: &[CallArg],
    ) -> Result<bool> {
        let resolved = match &callee.kind {
            ExprKind::Index { object, index } => {
                let ExprKind::Var(name) = &object.kind else {
                    return Ok(false);
                };
                if !self.program.generic_functions.contains_key(name) {
                    return Ok(false);
                }
                let type_args =
                    monomorph::type_args_from_index_expr(index).map_err(RuntimeError::msg)?;
                (name.clone(), type_args)
            }
            ExprKind::Var(name) => {
                if !self.program.generic_functions.contains_key(name) {
                    return Ok(false);
                }
                let template = self.program.generic_functions[name].clone();
                let type_args = self.infer_generic_type_args(&template, args)?;
                (name.clone(), type_args)
            }
            _ => return Ok(false),
        };
        let func = self.instantiate_generic(&resolved.0, resolved.1)?;
        for a in args {
            self.gen_expr(&a.value)?;
        }
        self.codegen.emit(Instruction::Push(Value::Function(func)));
        self.codegen.emit(Instruction::ResolveFuncTypes);
        self.codegen.emit(Instruction::Call { argc: args.len() });
        Ok(true)
    }

    fn infer_generic_type_args(
        &self,
        template: &GenericFunctionTemplate,
        args: &[CallArg],
    ) -> Result<Vec<Value>> {
        monomorph::infer_type_args_from_arg_exprs(
            &template.name,
            &template.type_params,
            &template.params,
            args,
            |e| self.infer_type_from_arg(e),
        )
        .map_err(RuntimeError::msg)
    }

    fn infer_type_from_arg(&self, expr: &Expr) -> Option<Value> {
        if let Some(ty) = monomorph::infer_type_from_expr(expr, "x") {
            return Some(ty);
        }
        match &expr.kind {
            ExprKind::Call { callee, .. } => {
                if let ExprKind::Var(name) = &callee.kind {
                    if self.program.struct_defs.contains_key(name) {
                        return Some(Value::type_ref(name.clone()));
                    }
                }
                None
            }
            _ => None,
        }
    }

    pub(super) fn compile_function(
        &mut self,
        name: &str,
        params: &[FuncParam],
        body: &Block,
        extras: CompileFnExtras<'_>,
    ) -> Result<FunctionObject> {
        let cooperative_cancel = crate::frontend::function_descriptors::has_cancel_flag(body);
        let CompileFnExtras {
            return_type,
            return_strong,
            return_wrapper,
            captured_names,
            is_generator,
            display_name,
        } = extras;
        let mut local_slots = HashMap::new();
        for (i, p) in params.iter().enumerate() {
            local_slots.insert(p.name.clone(), i);
        }
        // 为闭包捕获预留局部槽，避免 `let`/`BindFast` 覆盖捕获的 Cell。
        let mut captured_ordered: Vec<String> = captured_names.iter().cloned().collect();
        captured_ordered.sort();
        let mut next_local_slot = params.len();
        for name in &captured_ordered {
            if !local_slots.contains_key(name) {
                local_slots.insert(name.clone(), next_local_slot);
                next_local_slot += 1;
            }
        }
        let wrapper_for_func = return_wrapper.clone();
        let mut sub = Self {
            codegen: Codegen::new(),
            program: self.fresh_subprogram(),
            loop_break_labels: Vec::new(),
            loop_continue_labels: Vec::new(),
            loop_names: Vec::new(),
            loop_handler_depths: Vec::new(),
            loop_owns_stack_counter: Vec::new(),
            loop_owns_iterator: Vec::new(),
            handler_stack: Vec::new(),
            type_env: vec![HashMap::new()],
            macro_depth: self.macro_depth,
            match_expr_ends: Vec::new(),
            local_slots: Some(local_slots),
            next_local_slot,
            declared_temps: HashSet::new(),
            global_index: self.global_index.clone(),
            next_global_sym: self.next_global_sym,
            codegen_error: None,
            current_func: Some(name.to_string()),
            block_depth: 0,
            captured_names,
            current_return_wrapper: return_wrapper,
            yielding: is_generator,
            block_shadows: Vec::new(),
            block_declared: HashSet::new(),
            escaped_block_names: HashSet::new(),
            const_context: self.const_context.clone(),
        };
        for p in params {
            if let (Some(ty), true) = (&p.type_expr, p.type_strong) {
                sub.bind_type(&p.name, ty.clone(), true);
            }
            if let Some(pattern) = &p.pattern {
                sub.emit_load_name(&p.name);
                sub.gen_destruct_bind(pattern, true, true)?;
            }
        }
        // 隐式返回：块末尾产生值的语句（表达式 / if / match / …）留在栈上并 Ret；
        // 显式 `return` / `return expr` 仍走 Return；空 `return` → none。
        sub.gen_block(body, true)?;
        sub.gen_return_from_tos()?;
        if let Some(err) = sub.codegen_error.take() {
            return Err(err);
        }
        sub.codegen.patch_labels().map_err(RuntimeError::msg)?;
        let mut body = std::mem::take(&mut sub.codegen.code);
        let entry_env: Vec<Option<crate::specialize::Tag>> = params
            .iter()
            .map(|p| match (&p.type_expr, p.type_strong) {
                (Some(ty), true) => crate::specialize::tag_from_strong_type(ty),
                _ => None,
            })
            .collect();
        crate::specialize::specialize_with_entry(&mut body, &entry_env);
        let (compacted_body, body_remap) = crate::opcode::compact_bytecode(body);
        let (fused_body, body_remap2) = crate::opcode::peephole_fuse(compacted_body);
        body = fused_body;
        crate::stack_effect::verify_compiled(name, &body)?;
        let lm = crate::opcode::compact_parallel(&sub.codegen.line_map, &body_remap);
        let func_line_map = crate::opcode::compact_parallel(&lm, &body_remap2);
        let cm = crate::opcode::compact_parallel(&sub.codegen.column_map, &body_remap);
        let func_column_map = crate::opcode::compact_parallel(&cm, &body_remap2);
        // 子编译器的 `global_names` 可能含空洞：struct/原始类型经 `Push(type_ref)`
        // 不写入名字表，而 `len` 等仍占后续 `LoadGlobal` 下标 → `["", "len", …]`。
        // 不可对空串调用 `global_slot`（会偷占槽位），也不可把 `next_global_sym`
        // 回退到子编译器值（会与已合并槽冲突），否则随后的函数名
        // `StoreGlobal` 写到错误槽，`RegisterExport` 读到仍为 `none` 的绑定。
        let func_global_names = sub.program.global_names.clone();
        for name in &func_global_names {
            if name.is_empty() {
                continue;
            }
            self.global_slot(name);
        }
        if let Some(err) = self.codegen_error.take() {
            return Err(err);
        }
        self.next_global_sym = self.next_global_sym.max(sub.next_global_sym);
        let uses_name_map = crate::opcode::function_uses_name_map(&body);
        let track_frames = return_strong || crate::opcode::function_uses_try(&body);
        let flexible_params = params
            .iter()
            .any(|p| p.default_expr.is_some() || p.is_variadic || p.is_kwvariadic);
        let lightweight = !cooperative_cancel
            && !flexible_params
            && crate::opcode::function_lightweight(
                &body,
                uses_name_map,
                track_frames,
                return_strong,
            );
        let needs_arg_checks = params.iter().any(|p| p.type_strong || p.implicit);
        let hot = crate::hot_code::HotCode::encode(&body);
        let variadic_param_index = params.iter().position(|p| p.is_variadic);
        let kwvariadic_param_index = params.iter().position(|p| p.is_kwvariadic);
        let defaults: Vec<Option<Value>> = params
            .iter()
            .map(|p| p.default_expr.as_ref().and_then(const_default_value))
            .collect();
        // LoadGlobal 下标相对本函数编译时的名字表，必须与 module_env 一致；
        // 不可改用整脚本 global_names（REPL / 单态化时下标会错位）。
        let module_env = if func_global_names.is_empty() {
            None
        } else {
            Some(Arc::new(crate::opcode::ModuleGlobalEnv {
                global_names: func_global_names,
                globals: std::sync::Arc::new(crate::shared::SyncCell::new(HashMap::new())),
                package_id: String::new(),
                finalized: false,
            }))
        };
        let lw = lightweight && !is_generator;
        let has_defaults = defaults.iter().any(std::option::Option::is_some);
        let hot_call_argc = FunctionObject::compute_hot_call_argc(
            lw,
            is_generator,
            needs_arg_checks,
            params.len(),
            false,
            variadic_param_index.is_some(),
            kwvariadic_param_index.is_some(),
            has_defaults,
        );
        self.program.functions.extend(sub.program.functions);
        self.program.macros.extend(sub.program.macros);
        self.program.struct_defs.extend(sub.program.struct_defs);
        self.program.enum_defs.extend(sub.program.enum_defs);
        self.program.variant_defs.extend(sub.program.variant_defs);
        self.program.protocols.extend(sub.program.protocols);
        self.program
            .overload_tables
            .extend(sub.program.overload_tables);
        self.program
            .generic_functions
            .extend(sub.program.generic_functions);
        let func = FunctionObject {
            hot,
            entry_pc: 0,
            frame_slots: sub.next_local_slot,
            fast_locals: sub.next_local_slot,
            entry_label: 0,
            hot_call_argc,
            flags: crate::opcode::FuncFlags::pack(
                lw,
                needs_arg_checks,
                is_generator,
                track_frames,
                uses_name_map,
                return_strong,
                false,
                false,
            ),
            name: name.to_string(),
            display_name,
            cooperative_cancel,
            params: params.to_vec(),
            body: Arc::new(body.clone()),
            line_map: Arc::new(func_line_map),
            column_map: Arc::new(func_column_map),
            variadic_param_index,
            kwvariadic_param_index,
            defaults,
            captured: None,
            return_type: return_type.cloned(),
            return_wrapper: wrapper_for_func,
            param_types: Vec::new(),
            return_type_value: None,
            module_env,
            source: None,
            source_file: "<script>".into(),
            jit: Arc::new(crate::jit::JitFunction::new()),
        };
        Ok(func)
    }

    pub(super) fn emit_handler_exit_cleanups(&mut self, down_to: usize) {
        let handlers: Vec<OpenHandler> = self.handler_stack[down_to..].to_vec();
        for h in handlers.into_iter().rev() {
            match h {
                OpenHandler::Try => {
                    self.codegen.emit(Instruction::PopTry);
                }
                OpenHandler::With { ctx, runtime_scope } => {
                    self.codegen.emit(Instruction::PopTry);
                    if runtime_scope {
                        self.codegen.emit(Instruction::LeaveScope);
                    }
                    self.emit_load_temp(&ctx);
                    self.codegen.emit(Instruction::Push(Value::None));
                    self.codegen.emit(Instruction::Load("__with_exit__".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                    self.codegen.emit(Instruction::Pop);
                }
                OpenHandler::Defer { body } => {
                    self.codegen.emit(Instruction::PopTry);
                    // 已在注册时验证不含非局部控制流；普通表达式会自行 Pop，
                    // 因而不会破坏栈上暂存的返回值。
                    if let Err(error) = self.gen_block(&body, false) {
                        self.codegen_error = Some(error);
                    }
                }
            }
        }
    }

    /// `return` 前丢掉仍压在栈上的计数循环计数器。
    /// `keep_tos`：栈顶已是返回值，需先挪开再弹计数器。
    fn emit_discard_loop_stack_counters(&mut self, keep_tos: bool) {
        let n = self
            .loop_owns_stack_counter
            .iter()
            .filter(|&&owns| owns)
            .count();
        if n == 0 {
            return;
        }
        if keep_tos {
            let tmp = self.codegen.fresh_temp("__ret_keep");
            self.emit_store_temp(&tmp);
            for _ in 0..n {
                self.codegen.emit(Instruction::Pop);
            }
            self.emit_load_temp(&tmp);
        } else {
            for _ in 0..n {
                self.codegen.emit(Instruction::Pop);
            }
        }
    }

    pub(super) fn gen_return_expr(&mut self, expr: Option<&Expr>) -> Result<()> {
        if let (Some(e), Some(slots)) = (expr, self.local_slots.as_ref()) {
            if let ExprKind::Var(name) = &e.kind {
                if self.current_return_wrapper.is_none() {
                    if let Some(&slot) = slots.get(name.as_str()) {
                        if let Some(end) = self.match_expr_ends.last().copied() {
                            self.emit_handler_exit_cleanups(0);
                            self.emit_discard_loop_stack_counters(false);
                            self.codegen.emit(Instruction::LoadFast(slot));
                            self.codegen.emit(Instruction::Goto(end));
                        } else {
                            self.emit_handler_exit_cleanups(0);
                            self.emit_discard_loop_stack_counters(false);
                            self.codegen.emit(Instruction::RetFast(slot));
                        }
                        return Ok(());
                    }
                }
            }
        }
        if let Some(e) = expr {
            self.gen_expr(e)?;
        } else {
            self.codegen.emit(Instruction::Push(Value::None));
        }
        self.gen_return_from_tos()
    }

    /// 操作数栈顶已是返回值（隐式末尾表达式 / 已求值的 return 表达式）。
    pub(super) fn gen_return_from_tos(&mut self) -> Result<()> {
        if let Some(wrapper) = self.current_return_wrapper.clone() {
            // 解析期已将包装器中的 `_` 替换为 `__ret_wrapper_val`。
            let slot = self.ensure_local_slot(RET_WRAPPER_VAL);
            self.codegen.emit(Instruction::StoreFast(slot));
            self.gen_expr(&wrapper)?;
        }
        if let Some(end) = self.match_expr_ends.last().copied() {
            self.emit_handler_exit_cleanups(0);
            self.emit_discard_loop_stack_counters(true);
            self.codegen.emit(Instruction::Goto(end));
        } else {
            self.emit_handler_exit_cleanups(0);
            self.emit_discard_loop_stack_counters(true);
            self.codegen.emit(Instruction::Ret);
        }
        Ok(())
    }

    pub(super) fn compile_macro(
        &mut self,
        name: &str,
        param_name: &str,
        body: &Block,
    ) -> Result<MacroObject> {
        let mut local_slots = HashMap::new();
        local_slots.insert(param_name.to_string(), 0);
        let mut sub = Self {
            codegen: Codegen::new(),
            program: self.fresh_subprogram(),
            loop_break_labels: Vec::new(),
            loop_continue_labels: Vec::new(),
            loop_names: Vec::new(),
            loop_handler_depths: Vec::new(),
            loop_owns_stack_counter: Vec::new(),
            loop_owns_iterator: Vec::new(),
            handler_stack: Vec::new(),
            type_env: vec![HashMap::new()],
            macro_depth: 0,
            match_expr_ends: Vec::new(),
            local_slots: Some(local_slots),
            next_local_slot: 1,
            declared_temps: HashSet::new(),
            global_index: self.global_index.clone(),
            next_global_sym: self.next_global_sym,
            codegen_error: None,
            current_func: Some(name.to_string()),
            block_depth: 0,
            captured_names: HashSet::new(),
            current_return_wrapper: None,
            yielding: false,
            block_shadows: Vec::new(),
            block_declared: HashSet::new(),
            escaped_block_names: HashSet::new(),
            const_context: self.const_context.clone(),
        };
        sub.gen_block(body, true)?;
        sub.gen_return_from_tos()?;
        if let Some(err) = sub.codegen_error.take() {
            return Err(err);
        }
        sub.codegen.patch_labels().map_err(RuntimeError::msg)?;

        let mut mac = MacroObject::new(name, param_name, sub.codegen.code);
        let func = Arc::make_mut(&mut mac.function);
        func.line_map = Arc::new(sub.codegen.line_map);
        func.column_map = Arc::new(sub.codegen.column_map);
        func.module_env = Some(Arc::new(crate::opcode::ModuleGlobalEnv {
            global_names: sub.program.global_names,
            globals: Arc::new(crate::shared::SyncCell::new(HashMap::new())),
            package_id: String::new(),
            finalized: false,
        }));
        Ok(mac)
    }

    fn gen_frozen_ast_expr(&mut self, expr: &Expr) {
        let ast = runtime_ast::ast_from_expr(expr);
        self.codegen
            .emit(Instruction::Push(Value::RuntimeAst(Arc::new(ast))));
    }

    /// 宏体内，宏调用实参中的裸标识符在运行时指向宏参数。
    pub(super) fn gen_materialized_ast_expr(&mut self, expr: &Expr) -> Result<()> {
        if self.macro_depth > 0 {
            if let ExprKind::Var(name) = &expr.kind {
                self.codegen.emit(Instruction::Load(name.clone()));
                self.codegen.emit(Instruction::Load("__ast_clone__".into()));
                self.codegen.emit(Instruction::Call { argc: 1 });
                return Ok(());
            }
        }
        self.gen_frozen_ast_expr(expr);
        Ok(())
    }
}
