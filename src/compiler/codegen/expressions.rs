//! 表达式、f-string、枚举/变体与模块引用的字节码生成。

use super::*;

impl Generator {
    pub(super) fn gen_enum_decl(
        &mut self,
        name: &str,
        members: &[EnumMemberDecl],
        methods: &[EnumMethodDecl],
        visibility: Visibility,
        top_level: bool,
    ) -> Result<()> {
        let mut generate_func = None;
        let mut def_methods: HashMap<String, Arc<FunctionObject>> = HashMap::new();

        for method in methods {
            crate::enum_variant::validate_enum_method(method)?;
            let full_name = format!("{name}.{}", method.name);
            let func = self.compile_function(
                &full_name,
                &method.params,
                &method.body,
                CompileFnExtras {
                    return_type: None,
                    return_strong: false,
                    return_wrapper: None,
                    captured_names: HashSet::new(),
                    is_generator: false,
                    display_name: None,
                },
            )?;
            if method.name == "__generate__" {
                generate_func = Some(Arc::new(func));
            } else {
                def_methods.insert(method.name.clone(), Arc::new(func));
            }
        }

        if let Some(gen_func) = generate_func {
            self.emit_enum_all_dict(members)?;
            self.codegen
                .emit(Instruction::Push(Value::Function(gen_func)));
            self.codegen.emit(Instruction::Call { argc: 1 });
            let values_temp = self.codegen.fresh_temp("__enum_values");
            self.emit_store_temp(&values_temp);
            self.codegen
                .emit(Instruction::Push(Value::type_ref(name.to_string())));
            for m in members {
                self.codegen
                    .emit(Instruction::Push(Value::Text(m.name.clone())));
            }
            self.codegen.emit(Instruction::VecNew(members.len()));
            self.emit_load_temp(&values_temp);
            self.codegen
                .emit(Instruction::Load("__finalize_enum__".into()));
            self.codegen.emit(Instruction::Call { argc: 3 });
        } else {
            let member_infos =
                crate::enum_variant::default_enum_values(members, &self.const_context)?;
            let mut def = crate::value::EnumDef {
                name: name.to_string(),
                members: member_infos,
                methods: def_methods,
            };
            for (mname, func) in
                crate::enum_variant::builtin_enum_method_entries(name, &Arc::new(def.clone()))
            {
                def.methods.insert(mname, func);
            }
            self.program
                .enum_defs
                .insert(name.to_string(), Arc::new(def));
        }

        self.codegen
            .emit(Instruction::Push(Value::type_ref(name.to_string())));
        self.codegen.emit(Instruction::NewVar {
            name: name.to_string(),
            is_const: false,
        });
        self.emit_store_name(name);
        self.maybe_register_export(visibility, name, top_level);
        Ok(())
    }

    fn emit_enum_all_dict(&mut self, members: &[EnumMemberDecl]) -> Result<()> {
        // 正序压栈；`DictNew` 会恢复正序插入，成员表因此保持声明顺序。
        for m in members {
            self.codegen
                .emit(Instruction::Push(Value::Text(m.name.clone())));
            if let Some(expr) = &m.value {
                let num = crate::enum_variant::eval_const_num(expr, &self.const_context)?;
                self.codegen.emit(Instruction::Push(Value::Num(num)));
            } else {
                self.codegen.emit(Instruction::Push(Value::None));
            }
        }
        self.codegen.emit(Instruction::DictNew(members.len()));
        Ok(())
    }

    pub(super) fn emit_load_module_ref(&mut self, module: &ModuleRef) {
        match module {
            ModuleRef::Qualified(parts) => {
                self.codegen.emit(Instruction::FindMod(parts.clone()));
            }
            ModuleRef::FilePath { path, attrs } => {
                self.codegen.emit(Instruction::FindModFile(path.clone()));
                for attr in attrs {
                    self.codegen.emit(Instruction::GetAttr(attr.clone()));
                }
            }
        }
    }

    fn gen_fstring(&mut self, parts: &[FStringPart]) -> Result<()> {
        if parts.is_empty() {
            self.codegen
                .emit(Instruction::Push(Value::Text(String::new())));
            return Ok(());
        }
        let mut first = true;
        for part in parts {
            match part {
                FStringPart::Text(s) => {
                    self.codegen.emit(Instruction::Push(Value::Text(s.clone())));
                }
                FStringPart::Expr(expr) => {
                    self.gen_expr(expr)?;
                    self.codegen.emit(Instruction::Load("str".into()));
                    self.codegen.emit(Instruction::Call { argc: 1 });
                }
                FStringPart::Formatted { expr, spec } => {
                    self.gen_expr(expr)?;
                    self.codegen
                        .emit(Instruction::Push(Value::Text(spec.clone())));
                    self.codegen
                        .emit(Instruction::Load("__format_spec__".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                }
            }
            if first {
                first = false;
            } else {
                self.codegen.emit(Instruction::Add);
            }
        }
        Ok(())
    }

    pub(super) fn gen_variant_decl(
        &mut self,
        name: &str,
        type_params: &[(String, Option<Expr>)],
        cases: &[VariantCaseDecl],
        visibility: Visibility,
        top_level: bool,
    ) {
        let (vdef, struct_defs) =
            crate::enum_variant::build_variant_def(name, type_params.to_vec(), cases);
        self.program.variant_defs.insert(name.to_string(), vdef);
        for (sname, sdef) in struct_defs {
            self.program.struct_defs.insert(sname, sdef);
        }
        self.codegen
            .emit(Instruction::Push(Value::type_ref(name.to_string())));
        self.codegen.emit(Instruction::NewVar {
            name: name.to_string(),
            is_const: false,
        });
        self.emit_store_name(name);
        self.maybe_register_export(visibility, name, top_level);
    }

    pub(super) fn gen_block(&mut self, block: &Block, keep_last_value: bool) -> Result<()> {
        self.push_type_scope();
        let last_value_idx = block
            .iter()
            .rposition(|s| !matches!(s.stmt, Stmt::Comment { .. }));
        let produces_value =
            last_value_idx.is_some_and(|i| Self::stmt_yields_value(&block[i].stmt));
        self.gen_block_range(block, 0, keep_last_value && produces_value, last_value_idx)?;
        if keep_last_value && !produces_value {
            self.codegen.emit(Instruction::Push(Value::None));
        }
        self.pop_type_scope();
        Ok(())
    }

    /// 块内（含嵌套控制流）是否出现任何绑定声明；仅用于判断是否值得为
    /// `Stmt::Block` 建立新的 VM 词法帧。保守递归，避免改变 `if`/`match`
    /// 分支中声明的可见范围。
    pub(super) fn block_has_declarations(block: &Block) -> bool {
        block.iter().any(|located| match &located.stmt {
            Stmt::VarDecl { .. }
            | Stmt::DestructDecl { .. }
            | Stmt::FuncDecl { .. }
            | Stmt::ProtocolDecl { .. }
            | Stmt::StructDecl { .. }
            | Stmt::EnumDecl { .. }
            | Stmt::VariantDecl { .. }
            | Stmt::MacroDecl { .. }
            | Stmt::FriendFuncDecl { .. } => true,
            Stmt::Block(body) | Stmt::While { body, .. } | Stmt::Loop { body, .. } => {
                Self::block_has_declarations(body)
            }
            Stmt::For {
                body, else_block, ..
            } => {
                Self::block_has_declarations(body)
                    || else_block
                        .as_ref()
                        .is_some_and(Self::block_has_declarations)
            }
            Stmt::If {
                then_block,
                elifs,
                else_block,
                ..
            } => {
                Self::block_has_declarations(then_block)
                    || elifs.iter().any(|(_, b)| Self::block_has_declarations(b))
                    || else_block
                        .as_ref()
                        .is_some_and(Self::block_has_declarations)
            }
            Stmt::With { body, .. } => Self::block_has_declarations(body),
            Stmt::Defer(body) => Self::block_has_declarations(body),
            Stmt::Try {
                body,
                catches,
                else_block,
            } => {
                Self::block_has_declarations(body)
                    || catches
                        .iter()
                        .any(|c| Self::block_has_declarations(&c.body))
                    || else_block
                        .as_ref()
                        .is_some_and(Self::block_has_declarations)
            }
            Stmt::Match {
                cases, else_block, ..
            } => {
                cases.iter().any(|c| Self::block_has_declarations(&c.body))
                    || else_block
                        .as_ref()
                        .is_some_and(Self::block_has_declarations)
            }
            _ => false,
        })
    }

    fn gen_block_range(
        &mut self,
        block: &Block,
        start: usize,
        keep_last_value: bool,
        last_value_idx: Option<usize>,
    ) -> Result<()> {
        let mut i = start;
        while i < block.len() {
            if let Stmt::Defer(body) = &block[i].stmt {
                self.validate_defer_body(body)?;
                return self.gen_defer_region(block, i + 1, body, keep_last_value, last_value_idx);
            }
            let keep = keep_last_value && Some(i) == last_value_idx;
            self.gen_stmt(&block[i], keep)?;
            i += 1;
        }
        Ok(())
    }

    fn gen_defer_region(
        &mut self,
        block: &Block,
        rest_start: usize,
        cleanup: &Block,
        keep_last_value: bool,
        last_value_idx: Option<usize>,
    ) -> Result<()> {
        let catch = self.codegen.fresh_label();
        let success = self.codegen.fresh_label();
        let end = self.codegen.fresh_label();
        self.codegen.emit(Instruction::EnterTry {
            catch_label: catch,
            else_label: success,
            end_label: end,
        });
        self.handler_stack.push(OpenHandler::Defer {
            body: cleanup.clone(),
        });
        self.gen_block_range(block, rest_start, keep_last_value, last_value_idx)?;
        self.codegen.emit(Instruction::EndTry);
        self.handler_stack.pop();

        self.codegen.mark_label(success);
        self.gen_block(cleanup, false)?;
        self.codegen.emit(Instruction::Goto(end));

        self.codegen.mark_label(catch);
        // PopTry clears active_exception. Keep the original exception on the
        // operand stack while cleanup executes, then throw it into the outer
        // handler without popping that handler as Rethrow would do.
        self.codegen.emit(Instruction::PushExc);
        self.codegen.emit(Instruction::PopTry);
        self.gen_block(cleanup, false)?;
        self.codegen.emit(Instruction::Throw);
        self.codegen.mark_label(end);
        Ok(())
    }

    fn validate_defer_body(&self, block: &Block) -> Result<()> {
        fn invalid(stmt: &Stmt) -> bool {
            match stmt {
                Stmt::Return(_)
                | Stmt::Break(_)
                | Stmt::Continue(_)
                | Stmt::Yield(_)
                | Stmt::YieldFrom(_) => true,
                Stmt::If {
                    then_block,
                    elifs,
                    else_block,
                    ..
                } => {
                    then_block.iter().any(|s| invalid(&s.stmt))
                        || elifs
                            .iter()
                            .any(|(_, b)| b.iter().any(|s| invalid(&s.stmt)))
                        || else_block
                            .as_ref()
                            .is_some_and(|b| b.iter().any(|s| invalid(&s.stmt)))
                }
                Stmt::While { body, .. }
                | Stmt::Loop { body, .. }
                | Stmt::Block(body)
                | Stmt::Defer(body)
                | Stmt::With { body, .. } => body.iter().any(|s| invalid(&s.stmt)),
                Stmt::For {
                    body, else_block, ..
                } => {
                    body.iter().any(|s| invalid(&s.stmt))
                        || else_block
                            .as_ref()
                            .is_some_and(|b| b.iter().any(|s| invalid(&s.stmt)))
                }
                Stmt::Try {
                    body,
                    catches,
                    else_block,
                } => {
                    body.iter().any(|s| invalid(&s.stmt))
                        || catches
                            .iter()
                            .any(|c| c.body.iter().any(|s| invalid(&s.stmt)))
                        || else_block
                            .as_ref()
                            .is_some_and(|b| b.iter().any(|s| invalid(&s.stmt)))
                }
                Stmt::Match {
                    cases, else_block, ..
                } => {
                    cases
                        .iter()
                        .any(|c| c.body.iter().any(|s| invalid(&s.stmt)))
                        || else_block
                            .as_ref()
                            .is_some_and(|b| b.iter().any(|s| invalid(&s.stmt)))
                }
                _ => false,
            }
        }
        if block.iter().any(|s| invalid(&s.stmt)) {
            return Err(RuntimeError::msg(
                "defer body cannot contain return, break, continue, or yield",
            ));
        }
        Ok(())
    }

    /// 作为「块的值」时，这些语句能把结果留在操作数栈顶。
    const fn stmt_yields_value(stmt: &Stmt) -> bool {
        matches!(
            stmt,
            Stmt::Expr(_)
                | Stmt::If { .. }
                | Stmt::Match { .. }
                | Stmt::Try { .. }
                | Stmt::Block(_)
                | Stmt::With { .. }
        )
    }

    pub(super) fn gen_expr(&mut self, expr: &Expr) -> Result<()> {
        self.codegen.set_loc(expr.loc.line, expr.loc.column);
        let direct_const_call = match &expr.kind {
            ExprKind::Call { callee, .. } => match &callee.kind {
                ExprKind::Var(name) if self.const_context.is_const_function(name) => {
                    Some(name.as_str())
                }
                _ => None,
            },
            _ => None,
        };
        let foldable_shape = !matches!(
            expr.kind,
            ExprKind::Number(_)
                | ExprKind::String(_)
                | ExprKind::Bool(_)
                | ExprKind::None
                | ExprKind::Bytes(_)
                | ExprKind::List(_)
                | ExprKind::Dict(_)
                | ExprKind::Set(_)
        );
        match foldable_shape
            .then(|| self.const_context.try_eval(expr))
            .transpose()
            .map(|result| result.flatten())
        {
            Ok(Some(value))
                if !value_contains_frozen(&value)
                    || direct_const_call.is_some()
                    || matches!(&expr.kind, ExprKind::Var(name) if self.const_context.value(name).is_some())
                    || matches!(&expr.kind, ExprKind::Member { object, .. } if matches!(&object.kind, ExprKind::Var(name) if self.const_context.is_module(name))) =>
            {
                self.codegen.emit(Instruction::Push(value));
                return Ok(());
            }
            Ok(Some(_)) => {}
            Err(error) if direct_const_call.is_some() => return Err(error),
            // Opportunistic constant folding must not turn a runtime error into a
            // compile error (notably inside try/catch).
            Err(_) | Ok(None) => {}
        }
        if let Some(name) = direct_const_call {
            return Err(RuntimeError::msg(format!(
                "const func `{name}` requires compile-time arguments"
            )));
        }
        match &expr.kind {
            ExprKind::Const(v) => {
                self.codegen.emit(Instruction::Push((**v).clone()));
            }
            ExprKind::Number(n) => {
                match crate::value::number_literal(n)? {
                    Value::Num(Num::Small(value)) => {
                        self.codegen.emit(Instruction::PushSmall(value))
                    }
                    value => self.codegen.emit(Instruction::Push(value)),
                };
            }
            ExprKind::String(s) => {
                self.codegen.emit(Instruction::Push(Value::Text(s.clone())));
            }
            ExprKind::FString(parts) => {
                self.gen_fstring(parts)?;
            }
            ExprKind::Bool(b) => {
                self.codegen.emit(Instruction::Push(Value::Bool(*b)));
            }
            ExprKind::None => {
                self.codegen.emit(Instruction::Push(Value::None));
            }
            ExprKind::Var(name) => {
                self.emit_load_name(name);
            }
            ExprKind::Placeholder => {
                return Err(RuntimeError::msg(
                    "internal error: unresolved '_' (expected fill at parse time)",
                ));
            }
            ExprKind::Unary { op, operand } => {
                self.gen_expr(operand)?;
                match op {
                    UnaryOp::Neg => {
                        self.codegen.emit(Instruction::Neg);
                    }
                    UnaryOp::Not => {
                        self.codegen.emit(Instruction::Not);
                    }
                    UnaryOp::TruthyNot => {
                        self.codegen.emit(Instruction::TruthyNot);
                    }
                    UnaryOp::Invert => {
                        self.codegen.emit(Instruction::Invert);
                    }
                }
            }
            ExprKind::Binary { op, left, right } => {
                match op {
                    BinaryOp::And => {
                        let end = self.codegen.fresh_label();
                        let rest = self.codegen.fresh_label();
                        let temp = self.codegen.fresh_temp("__sc_and");
                        self.gen_expr(left)?;
                        self.emit_store_temp(&temp);
                        self.emit_load_temp(&temp);
                        self.codegen.emit(Instruction::GotoIfNot(end));
                        self.gen_expr(right)?;
                        self.codegen.emit(Instruction::Goto(rest));
                        self.codegen.mark_label(end);
                        self.emit_load_temp(&temp);
                        self.codegen.mark_label(rest);
                    }
                    BinaryOp::Or => {
                        let use_left = self.codegen.fresh_label();
                        let end = self.codegen.fresh_label();
                        let temp = self.codegen.fresh_temp("__sc_or");
                        self.gen_expr(left)?;
                        self.emit_store_temp(&temp);
                        self.emit_load_temp(&temp);
                        self.codegen.emit(Instruction::GotoIf(use_left));
                        self.gen_expr(right)?;
                        self.codegen.emit(Instruction::Goto(end));
                        self.codegen.mark_label(use_left);
                        self.emit_load_temp(&temp);
                        self.codegen.mark_label(end);
                    }
                    _ => {
                        self.gen_expr(left)?;
                        self.gen_expr(right)?;
                        let instr = match op {
                            BinaryOp::Add => Instruction::Add,
                            BinaryOp::Sub => Instruction::Sub,
                            BinaryOp::Mul => Instruction::Mul,
                            BinaryOp::Div => Instruction::Div,
                            BinaryOp::Mod => Instruction::Mod,
                            BinaryOp::Pow => Instruction::Pow,
                            BinaryOp::BitAnd => Instruction::BitAnd,
                            BinaryOp::BitOr => Instruction::BitOr,
                            BinaryOp::BitXor => Instruction::BitXor,
                            BinaryOp::LShift => Instruction::LShift,
                            BinaryOp::RShift => Instruction::RShift,
                            BinaryOp::Eq => Instruction::Eq,
                            BinaryOp::Ne => Instruction::Ne,
                            BinaryOp::Lt => Instruction::Lt,
                            BinaryOp::Le => Instruction::Le,
                            BinaryOp::Gt => Instruction::Gt,
                            BinaryOp::Ge => Instruction::Ge,
                            BinaryOp::In => Instruction::In,
                            BinaryOp::Is => Instruction::Is,
                            BinaryOp::IsNot => Instruction::IsNot,
                            // And/Or 应在短路 lowering 阶段被消除；到达此处属内部错误。
                            BinaryOp::And | BinaryOp::Or => {
                                return Err(RuntimeError::msg(
                                    "internal: And/Or must be lowered to short-circuit before codegen (theoretically unreachable)",
                                ));
                            }
                        };
                        self.codegen.emit(instr);
                    }
                }
            }
            ExprKind::Call { callee, args } => {
                let has_named = args.iter().any(|a| a.name.is_some());
                let has_kwsplat = args.iter().any(|a| a.is_kwsplat);
                let has_splat = args.iter().any(|a| a.is_splat);
                if has_named || has_kwsplat {
                    self.gen_call_args_and_kwargs(args)?;
                    self.gen_expr(callee)?;
                    self.codegen.emit(Instruction::CallEx);
                } else if has_splat {
                    self.codegen.emit(Instruction::VecNew(0));
                    for a in args {
                        if a.is_splat {
                            self.gen_expr(&a.value)?;
                            self.codegen.emit(Instruction::ListExtend);
                        } else {
                            self.gen_expr(&a.value)?;
                            self.codegen.emit(Instruction::ListAppend);
                        }
                    }
                    self.gen_expr(callee)?;
                    self.codegen.emit(Instruction::CallList);
                } else if self.try_emit_generic_call(callee, args)? {
                } else if self.is_self_call(callee) && !self.current_func_has_flexible_params() {
                    for a in args {
                        self.gen_expr(&a.value)?;
                    }
                    self.codegen
                        .emit(Instruction::CallSelf { argc: args.len() });
                } else {
                    for a in args {
                        self.gen_expr(&a.value)?;
                    }
                    self.gen_expr(callee)?;
                    self.codegen.emit(Instruction::Call { argc: args.len() });
                }
            }
            ExprKind::Member { object, field } => {
                self.gen_expr(object)?;
                self.codegen.emit(Instruction::GetAttr(field.clone()));
            }
            ExprKind::Index { object, index } => {
                if let ExprKind::Var(name) = &object.kind
                    && self.program.generic_functions.contains_key(name)
                {
                    let type_args =
                        monomorph::type_args_from_index_expr(index).map_err(RuntimeError::msg)?;
                    let func = self.instantiate_generic(name, type_args)?;
                    self.codegen.emit(Instruction::Push(Value::Function(func)));
                    self.codegen.emit(Instruction::ResolveFuncTypes);
                    return Ok(());
                }
                self.gen_expr(object)?;
                if self.expr_is_generic_type_formable(object) {
                    self.gen_type_index_operand(index)?;
                } else {
                    self.gen_expr(index)?;
                }
                self.codegen.emit(Instruction::Index);
            }
            ExprKind::List(elems) => {
                for e in elems {
                    self.gen_expr(e)?;
                }
                self.codegen.emit(Instruction::VecNew(elems.len()));
            }
            ExprKind::ListComp {
                elem,
                items,
                guards,
            } => {
                self.gen_list_comp(elem, items, guards)?;
            }
            ExprKind::SetComp {
                elem,
                items,
                guards,
            } => {
                self.gen_set_comp(elem, items, guards)?;
            }
            ExprKind::DictComp {
                key,
                value,
                items,
                guards,
            } => {
                self.gen_dict_comp(key, value, items, guards)?;
            }
            ExprKind::GeneratorExp {
                elem,
                items,
                guards,
            } => {
                self.gen_generator_exp(elem, items, guards)?;
            }
            ExprKind::Dict(entries) => {
                for (k, v) in entries {
                    self.gen_expr(k)?;
                    self.gen_expr(v)?;
                }
                self.codegen.emit(Instruction::DictNew(entries.len()));
            }
            ExprKind::Set(elems) => {
                for e in elems {
                    self.gen_expr(e)?;
                }
                self.codegen.emit(Instruction::SetNew(elems.len()));
            }
            ExprKind::Tuple(elems) => {
                for e in elems {
                    self.gen_expr(e)?;
                }
                self.codegen.emit(Instruction::TupleNew(elems.len()));
            }
            ExprKind::Bytes(bytes) => {
                self.codegen
                    .emit(Instruction::Push(Value::Bytes(Arc::new(bytes.clone()))));
            }
            ExprKind::DoFunc {
                params,
                body,
                return_type,
                return_strong,
                return_wrapper,
            } => {
                let free_all = free_vars::free_vars_with_return_wrapper(
                    params,
                    body,
                    return_wrapper.as_deref(),
                );
                // 只捕获词法局部；模块级名字留在函数内用 LoadGlobal / module_env。
                let free: Vec<String> = free_all
                    .into_iter()
                    .filter(|n| self.is_enclosing_local(n))
                    .collect();
                let captured: HashSet<String> = free.iter().cloned().collect();
                let is_generator = crate::ast::block_has_yield(body);
                let func = self.compile_function(
                    "<do>",
                    params,
                    body,
                    CompileFnExtras {
                        return_type: return_type.as_deref(),
                        return_strong: *return_strong,
                        return_wrapper: return_wrapper.as_ref().map(|b| *b.clone()),
                        captured_names: captured,
                        is_generator,
                        display_name: None,
                    },
                )?;
                self.emit_function_value_with_defaults(params, func)?;
                self.emit_closure_capture(&free);
            }
            ExprKind::Pipeline {
                left,
                right,
                pipe_name,
            } => {
                self.gen_expr(left)?;
                self.emit_store_temp(pipe_name);
                self.gen_expr(right)?;
            }
            ExprKind::Slice {
                object,
                start,
                end,
                step,
            } => {
                self.gen_expr(object)?;
                self.gen_slice_bound(start.as_deref())?;
                self.gen_slice_bound(end.as_deref())?;
                self.gen_slice_bound(step.as_deref())?;
                self.codegen.emit(Instruction::SliceGet);
            }
            ExprKind::TypeConvert { type_expr, value } => {
                if self.macro_depth > 0 {
                    self.gen_materialized_ast_expr(value)?;
                    self.gen_materialized_ast_expr(type_expr)?;
                    self.codegen
                        .emit(Instruction::Load("__ast_type_convert__".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                } else {
                    // 类型侧按普通表达式求值（getattr），不拼点分 TypeRef 路径。
                    self.gen_expr(type_expr)?;
                    self.gen_expr(value)?;
                    self.codegen.emit(Instruction::Load("convert".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                }
            }
            ExprKind::MacroCall { name, tokens, .. } => {
                // §4.3：编译为 eval(name(<tokens 作为 list[token]>))。
                let list: Vec<Value> = tokens
                    .iter()
                    .map(|t| Value::Token(Arc::new(t.clone())))
                    .collect();
                self.codegen
                    .emit(Instruction::Push(Value::List(Shared::new(list))));
                self.codegen.emit(Instruction::LoadMacro(name.clone()));
                self.codegen.emit(Instruction::MacroCall { argc: 1 });
                self.codegen.emit(Instruction::Load("eval".into()));
                self.codegen.emit(Instruction::Call { argc: 1 });
            }
            ExprKind::Quote {
                hygienic_names,
                placeholders,
                body,
            } => {
                self.emit_text_list(hygienic_names);
                self.emit_text_list(placeholders);
                let body_ast = runtime_ast::ast_from_block(body);
                self.codegen
                    .emit(Instruction::Push(Value::RuntimeAst(Arc::new(body_ast))));
                self.codegen.emit(Instruction::Load("quote".into()));
                self.codegen.emit(Instruction::Call { argc: 3 });
            }
            ExprKind::QuoteToken {
                hygienic_names,
                placeholders,
                tokens,
                ..
            } => {
                self.emit_text_list(hygienic_names);
                self.emit_text_list(placeholders);
                let tok_vals: Vec<Value> = tokens
                    .iter()
                    .map(|t| Value::Token(Arc::new(t.clone())))
                    .collect();
                self.codegen
                    .emit(Instruction::Push(Value::List(Shared::new(tok_vals))));
                self.codegen.emit(Instruction::Load("quote_token".into()));
                self.codegen.emit(Instruction::Call { argc: 3 });
            }
            ExprKind::IfThenElse {
                cond,
                then_expr,
                else_expr,
            } => {
                let else_label = self.codegen.fresh_label();
                let end = self.codegen.fresh_label();
                self.gen_expr(cond)?;
                self.codegen.emit(Instruction::GotoIfNot(else_label));
                self.gen_expr(then_expr)?;
                self.codegen.emit(Instruction::Goto(end));
                self.codegen.mark_label(else_label);
                self.gen_expr(else_expr)?;
                self.codegen.mark_label(end);
            }
            ExprKind::Handle { operand } => {
                let catch_label = self.codegen.fresh_label();
                let end_label = self.codegen.fresh_label();
                self.codegen.emit(Instruction::EnterTry {
                    catch_label,
                    else_label: 0,
                    end_label,
                });
                // 与 try 一样入栈，使 loop 内 break/continue 能补发 PopTry。
                self.handler_stack.push(OpenHandler::Try);
                self.gen_expr(operand)?;
                self.codegen.emit(Instruction::Goto(end_label));
                self.codegen.mark_label(catch_label);
                self.codegen.emit(Instruction::Push(Value::None));
                self.codegen.mark_label(end_label);
                self.handler_stack.pop();
                self.codegen.emit(Instruction::PopTry);
            }
            ExprKind::Go { operand } => {
                self.gen_go_operand(operand)?;
            }
            ExprKind::ParFor { items, body } => {
                self.gen_par_for(items, body)?;
            }
            ExprKind::ParBlock { exprs } => {
                self.gen_par_block(exprs)?;
            }
            ExprKind::Snap { operand } => {
                self.gen_expr(operand)?;
                self.codegen.emit(Instruction::Snap);
            }
            ExprKind::TryPropagate { operand } => {
                if self.current_func.is_none() || self.yielding {
                    return Err(RuntimeError::msg(
                        "? is only valid inside a non-generator function",
                    ));
                }
                let success = self.codegen.fresh_label();
                let value = self.codegen.fresh_temp("__try_value");
                self.gen_expr(operand)?;
                self.emit_store_temp(&value);
                self.emit_load_temp(&value);
                self.codegen
                    .emit(Instruction::Load("__try_failed__".into()));
                self.codegen.emit(Instruction::Call { argc: 1 });
                self.codegen.emit(Instruction::GotoIfNot(success));
                self.emit_load_temp(&value);
                self.gen_return_from_tos()?;
                self.codegen.mark_label(success);
                self.emit_load_temp(&value);
                self.codegen
                    .emit(Instruction::Load("__try_unwrap__".into()));
                self.codegen.emit(Instruction::Call { argc: 1 });
            }
            ExprKind::Await { operand } => {
                if matches!(operand.kind, ExprKind::Call { .. }) {
                    self.gen_go_operand(operand)?;
                } else {
                    self.gen_expr(operand)?;
                }
                self.codegen.emit(Instruction::Await);
            }
            ExprKind::Suspend => {
                self.emit_suspend_expr();
            }
            ExprKind::Select { cases, else_block } => {
                self.gen_select(cases, else_block.as_ref())?;
            }
            ExprKind::NamedAssign { name, value } => {
                self.gen_expr(value)?;
                self.emit_bind_name(name);
                self.emit_load_name(name);
            }
            ExprKind::Match {
                subject,
                cases,
                else_block,
            } => {
                let end = self.codegen.fresh_label();
                self.match_expr_ends.push(end);
                self.gen_match(subject, cases, else_block.as_ref(), true)?;
                self.match_expr_ends.pop();
                self.codegen.mark_label(end);
            }
        }
        Ok(())
    }
}
