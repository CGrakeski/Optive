//! 语句与结构化控制流的字节码生成。

use super::*;

impl Generator {
    pub(super) fn gen_stmt(&mut self, located: &LocatedStmt, top_level: bool) -> Result<()> {
        self.codegen.set_loc(located.line, located.column);
        let stmt = &located.stmt;
        match stmt {
            Stmt::VarDecl {
                name,
                is_const,
                is_var,
                init,
                type_expr,
                type_strong,
                visibility,
                ..
            } => {
                let immutable = *is_const || !*is_var;
                if self.current_func.is_some() && self.local_slots.is_some() {
                    if self.block_depth > 0
                        && let Some(set) = self.block_shadows.last_mut()
                    {
                        set.insert(name.clone());
                    }
                    let slot = self.ensure_local_slot(name);
                    if let Some(init) = init {
                        self.gen_expr(init)?;
                        if *type_strong && let Some(ty) = type_expr {
                            self.emit_type_check(ty)?;
                        }
                    } else {
                        self.codegen.emit(Instruction::Push(Value::None));
                    }
                    self.codegen.emit(Instruction::BindFast {
                        slot,
                        name: name.clone(),
                        is_const: immutable,
                    });
                } else if self.current_func.is_none() && self.block_depth > 0 {
                    if let Some(set) = self.block_shadows.last_mut() {
                        set.insert(name.clone());
                    }
                    self.block_declared.insert(name.clone());
                    self.codegen.emit(Instruction::NewVar {
                        name: name.clone(),
                        is_const: immutable,
                    });
                    if let Some(init) = init {
                        self.gen_expr(init)?;
                        if *type_strong && let Some(ty) = type_expr {
                            self.emit_type_check(ty)?;
                        }
                        self.emit_store_name(name);
                    }
                } else if self.is_fast_local(name) {
                    if let Some(init) = init {
                        self.gen_expr(init)?;
                        if *type_strong && let Some(ty) = type_expr {
                            self.emit_type_check(ty)?;
                        }
                    } else {
                        self.codegen.emit(Instruction::Push(Value::None));
                    }
                    let slot = self.ensure_local_slot(name);
                    self.codegen.emit(Instruction::StoreFast(slot));
                    if immutable {
                        // Script fast locals need their first store before the
                        // binding becomes immutable. `NewVar` seals subsequent
                        // stores without changing the already initialized slot.
                        self.codegen.emit(Instruction::NewVar {
                            name: name.clone(),
                            is_const: true,
                        });
                    }
                } else {
                    self.codegen.emit(Instruction::NewVar {
                        name: name.clone(),
                        is_const: immutable,
                    });
                    if let Some(init) = init {
                        self.gen_expr(init)?;
                        if *type_strong && let Some(ty) = type_expr {
                            self.emit_type_check(ty)?;
                        }
                        self.emit_store_name(name);
                    }
                }
                if let Some(ty) = type_expr
                    && *type_strong
                {
                    self.bind_type(name, ty.clone(), true);
                }
                self.maybe_register_export(*visibility, name, top_level);
            }
            Stmt::DestructDecl {
                pattern,
                init,
                is_const,
                is_var,
                visibility,
                ..
            } => {
                self.gen_expr(init)?;
                self.gen_destruct_bind(pattern, *is_const || !*is_var, true)?;
                if top_level {
                    for name in destruct_bound_names(pattern) {
                        self.maybe_register_export(*visibility, &name, true);
                    }
                }
            }
            Stmt::DestructAssign { pattern, value } => {
                self.gen_expr(value)?;
                self.gen_destruct_bind(pattern, false, false)?;
            }
            Stmt::Assign { target, value } => match target {
                LValue::Member { object, field } => {
                    self.gen_expr(object)?;
                    self.gen_expr(value)?;
                    self.codegen.emit(Instruction::SetField(field.clone()));
                }
                LValue::Index { object, index } => {
                    self.gen_expr(object)?;
                    self.gen_expr(index)?;
                    self.gen_expr(value)?;
                    self.codegen.emit(Instruction::IndexSet);
                }
                LValue::Slice {
                    object,
                    start,
                    end,
                    step,
                } => {
                    self.gen_expr(object)?;
                    self.gen_slice_bound(start.as_deref())?;
                    self.gen_slice_bound(end.as_deref())?;
                    self.gen_slice_bound(step.as_deref())?;
                    self.gen_expr(value)?;
                    self.codegen.emit(Instruction::SliceSet);
                }
                LValue::Name(name) => {
                    self.gen_expr(value)?;
                    if let Some(ty) = self.lookup_strict_type(name).cloned() {
                        self.emit_type_check(&ty)?;
                    }
                    self.emit_store_name(name);
                }
            },
            Stmt::FuncDecl {
                name,
                type_params,
                params,
                body,
                return_type,
                return_strong,
                return_wrapper,
                visibility,
                decorators,
                is_generator,
                is_const,
                descriptors,
            } => {
                if *is_const {
                    return Ok(());
                }
                let is_gen = *is_generator;
                let display_name = self.function_display_name(descriptors)?;
                if type_params.is_empty() {
                    let free = if self.local_slots.is_some() {
                        free_vars::free_vars_with_return_wrapper(
                            params,
                            body,
                            return_wrapper.as_ref(),
                        )
                        .into_iter()
                        .filter(|n| self.is_enclosing_local(n))
                        .collect()
                    } else {
                        Vec::new()
                    };
                    let captured: HashSet<String> = free.iter().cloned().collect();
                    let func = self.compile_function(
                        name,
                        params,
                        body,
                        CompileFnExtras {
                            return_type: return_type.as_ref(),
                            return_strong: *return_strong,
                            return_wrapper: return_wrapper.clone(),
                            captured_names: captured,
                            is_generator: is_gen,
                            display_name: display_name.clone(),
                        },
                    )?;
                    self.program
                        .functions
                        .insert(name.clone(), Arc::new(func.clone()));
                    self.emit_function_value_with_defaults(params, func)?;
                    self.emit_closure_capture(&free);
                } else {
                    let template = Arc::new(GenericFunctionTemplate {
                        name: name.clone(),
                        display_name,
                        type_params: type_params.clone(),
                        params: params.clone(),
                        body: body.clone(),
                        return_type: return_type.clone(),
                        return_strong: *return_strong,
                        return_wrapper: return_wrapper.clone(),
                        is_generator: is_gen,
                        source: None,
                        source_file: "<script>".into(),
                    });
                    self.program
                        .generic_functions
                        .insert(name.clone(), template.clone());
                    self.codegen
                        .emit(Instruction::Push(Value::GenericFunction(template)));
                }
                self.gen_apply_decorators(decorators)?;
                if self.is_fast_local(name) {
                    let slot = self.ensure_local_slot(name);
                    self.codegen.emit(Instruction::StoreFast(slot));
                } else {
                    self.codegen.emit(Instruction::NewVar {
                        name: name.clone(),
                        is_const: false,
                    });
                    self.emit_store_name(name);
                }
                self.maybe_register_export(*visibility, name, top_level);
            }
            Stmt::ProtocolDecl {
                name,
                members,
                visibility,
            } => {
                let def = Arc::new(protocol::protocol_from_members(
                    name.clone(),
                    members.clone(),
                ));
                self.program.protocols.insert(name.clone(), def);
                self.codegen
                    .emit(Instruction::Push(Value::type_ref(name.clone())));
                self.codegen.emit(Instruction::NewVar {
                    name: name.clone(),
                    is_const: true,
                });
                self.emit_store_name(name);
                self.maybe_register_export(*visibility, name, top_level);
            }
            Stmt::MacroDecl {
                name,
                is_const: _,
                param_name,
                body,
                visibility,
            } => {
                // const macro 与运行期 macro 都编译为普通函数；
                // const 语义（编译期展开预算）由调用点的 eval 路径等价承载。
                let mac = self.compile_macro(name, param_name, body)?;
                self.program
                    .macros
                    .insert(name.clone(), Arc::new(mac.clone()));
                self.codegen
                    .emit(Instruction::Push(Value::Macro(Arc::new(mac))));
                self.codegen.emit(Instruction::NewVar {
                    name: name.clone(),
                    is_const: false,
                });
                self.codegen.emit(Instruction::Store(name.clone()));
                self.maybe_register_export(*visibility, name, top_level);
            }
            Stmt::FriendFuncDecl {
                name,
                params,
                body,
                return_type,
                return_strong,
                return_wrapper,
                visibility,
            } => {
                if let (Some(params), Some(body)) = (params, body) {
                    let handler = self.compile_function(
                        &format!("{name}.__dispatch__"),
                        params,
                        body,
                        CompileFnExtras {
                            return_type: return_type.as_ref(),
                            return_strong: *return_strong,
                            return_wrapper: return_wrapper.clone(),
                            captured_names: HashSet::new(),
                            is_generator: false,
                            display_name: None,
                        },
                    )?;
                    self.codegen
                        .emit(Instruction::Push(Value::Text(name.clone())));
                    self.codegen
                        .emit(Instruction::Push(Value::Function(Arc::new(handler))));
                    self.codegen.emit(Instruction::ResolveFuncTypes);
                    self.codegen
                        .emit(Instruction::Load("__register_dispatch_handler__".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                } else {
                    self.codegen
                        .emit(Instruction::Push(Value::Text(name.clone())));
                    self.codegen
                        .emit(Instruction::Load("__ensure_dispatch__".into()));
                    self.codegen.emit(Instruction::Call { argc: 1 });
                }
                self.maybe_register_export(*visibility, name, top_level);
            }
            Stmt::Return(expr) => {
                if self.yielding {
                    // 8B：`return expr` ≡ 再 yield 一次后结束；裸 return 直接结束。
                    if let Some(e) = expr {
                        self.gen_expr(e)?;
                        self.codegen.emit(Instruction::Yield);
                    }
                    self.codegen.emit(Instruction::Push(Value::None));
                    self.gen_return_from_tos()?;
                } else {
                    self.gen_return_expr(expr.as_ref())?;
                }
            }
            Stmt::Yield(expr) => {
                if !self.yielding {
                    return Err(RuntimeError::msg(
                        "`yield` is only valid inside a generator function or do",
                    ));
                }
                if let Some(e) = expr {
                    self.gen_expr(e)?;
                } else {
                    self.codegen.emit(Instruction::Push(Value::None));
                }
                self.codegen.emit(Instruction::Yield);
            }
            Stmt::YieldFrom(expr) => {
                if !self.yielding {
                    return Err(RuntimeError::msg(
                        "`yield from` is only valid inside a generator function or do",
                    ));
                }
                self.gen_expr(expr)?;
                self.codegen.emit(Instruction::YieldFrom);
            }
            Stmt::Expr(e) => {
                self.gen_expr(e)?;
                if top_level {
                    // 顶层保留栈顶值供 REPL / 最后结果
                } else {
                    self.codegen.emit(Instruction::Pop);
                }
            }
            Stmt::If {
                cond,
                then_block,
                elifs,
                else_block,
            } => {
                self.gen_if(cond, then_block, elifs, else_block.as_ref(), top_level)?;
            }
            Stmt::While { label, cond, body } => {
                let start = self.codegen.fresh_label();
                let end = self.codegen.fresh_label();
                self.codegen.mark_label(start);
                self.gen_expr(cond)?;
                self.codegen.emit(Instruction::GotoIfNot(end));
                self.push_loop_context(end, start, label.as_deref(), false, false);
                self.gen_block(body, false)?;
                self.pop_loop_context();
                self.codegen.emit(Instruction::Goto(start));
                self.codegen.mark_label(end);
            }
            Stmt::Loop { label, count, body } => {
                let start = self.codegen.fresh_label();
                let end = self.codegen.fresh_label();
                let owns_counter = count.is_some();
                if let Some(c) = count {
                    self.gen_expr(c)?;
                }
                self.codegen.mark_label(start);
                if owns_counter {
                    let done = self.codegen.fresh_label();
                    self.codegen.emit(Instruction::LoopCountdown(done));
                    self.push_loop_context(end, start, label.as_deref(), true, false);
                    self.gen_block(body, false)?;
                    self.pop_loop_context();
                    self.codegen.emit(Instruction::Goto(start));
                    self.codegen.mark_label(done);
                    // break 跳向 `end`；与 `done` 同 PC，否则 patch_labels 报 undefined label。
                    self.codegen.mark_label(end);
                } else {
                    self.push_loop_context(end, start, label.as_deref(), false, false);
                    self.gen_block(body, false)?;
                    self.pop_loop_context();
                    self.codegen.emit(Instruction::Goto(start));
                    self.codegen.mark_label(end);
                }
            }
            Stmt::For {
                label,
                items,
                body,
                else_block,
            } => {
                self.gen_for(label.as_deref(), items, body, else_block.as_ref())?;
            }
            Stmt::Break(label) => {
                let index = self.loop_index(label.as_deref(), "break")?;
                let lbl = self.loop_break_labels[index];
                let depth = self.loop_handler_depths[index];
                self.emit_handler_exit_cleanups(depth);
                // Discard inner loop frames from innermost to outermost. The target
                // `for` frame is retained because its end label performs IterEnd.
                for nested in (index + 1..self.loop_names.len()).rev() {
                    if self.loop_owns_stack_counter[nested] {
                        self.codegen.emit(Instruction::Pop);
                    } else if self.loop_owns_iterator[nested] {
                        self.codegen.emit(Instruction::IterEnd);
                    }
                }
                if self.loop_owns_stack_counter[index] {
                    self.codegen.emit(Instruction::Pop);
                }
                self.codegen.emit(Instruction::Goto(lbl));
            }
            Stmt::Continue(label) => {
                let index = self.loop_index(label.as_deref(), "continue")?;
                let lbl = self.loop_continue_labels[index];
                let depth = self.loop_handler_depths[index];
                self.emit_handler_exit_cleanups(depth);
                // Preserve the target loop's own counter, discard nested ones.
                for nested in (index + 1..self.loop_names.len()).rev() {
                    if self.loop_owns_stack_counter[nested] {
                        self.codegen.emit(Instruction::Pop);
                    } else if self.loop_owns_iterator[nested] {
                        self.codegen.emit(Instruction::IterEnd);
                    }
                }
                self.codegen.emit(Instruction::Goto(lbl));
            }
            Stmt::Defer(_) => {
                return Err(RuntimeError::msg(
                    "internal: defer must be compiled as part of its enclosing block",
                ));
            }
            Stmt::Block(stmts) => {
                // 没有任何声明的块不需要新的词法帧；多压一层空帧会让对捕获
                // 局部（Cell）的赋值落进新帧，无法回写调用方/外层作用域。
                if Self::block_has_declarations(stmts) {
                    self.codegen.emit(Instruction::EnterScope);
                    self.block_depth += 1;
                    self.block_shadows.push(HashSet::new());
                    self.gen_block(stmts, top_level)?;
                    self.block_shadows.pop();
                    self.block_depth -= 1;
                    self.codegen.emit(Instruction::LeaveScope);
                } else {
                    self.gen_block(stmts, top_level)?;
                }
            }
            Stmt::StructDecl {
                visibility,
                typed,
                name,
                type_params,
                base,
                fields,
                methods,
                layout,
                ..
            } => {
                let own_field_names: Vec<String> = fields.iter().map(|f| f.name.clone()).collect();
                let own_mutable: Vec<bool> = fields.iter().map(|f| f.mutable).collect();
                let own_field_types: Vec<FieldTypeInfo> = fields
                    .iter()
                    .map(|f| FieldTypeInfo {
                        type_expr: f.type_expr.clone(),
                        strict: Self::field_strict(*typed, f.type_strong, f.type_expr.as_ref()),
                    })
                    .collect();
                // 继承：把基类字段并入前面。子类同名字段覆盖元数据，但保留基类
                // 首次出现的位置；这样构造参数顺序与 `let`/`var` 声明顺序一致。
                let mut field_names = own_field_names.clone();
                let mut mutable = own_mutable.clone();
                let mut field_types = own_field_types.clone();
                let mut base_field_defaults: Vec<Option<Arc<FunctionObject>>> = Vec::new();
                if let Some(base_name) = base {
                    let inherited = self.program.struct_defs.get(base_name).map(|d| {
                        (
                            d.fields.clone(),
                            d.mutable_fields.clone(),
                            d.field_types.clone(),
                            d.field_defaults.clone(),
                        )
                    });
                    if let Some((base_fields, base_mutable, base_types, base_defaults)) = inherited
                    {
                        let mut merged_names: Vec<String> = Vec::new();
                        let mut merged_mutable: Vec<bool> = Vec::new();
                        let mut merged_types: Vec<FieldTypeInfo> = Vec::new();
                        let mut merged_defaults: Vec<Option<Arc<FunctionObject>>> = Vec::new();
                        for (i, n) in base_fields.iter().enumerate() {
                            merged_names.push(n.clone());
                            merged_mutable.push(base_mutable.get(i).copied().unwrap_or(false));
                            merged_types.push(base_types.get(i).cloned().unwrap_or(
                                FieldTypeInfo {
                                    type_expr: None,
                                    strict: false,
                                },
                            ));
                            merged_defaults.push(base_defaults.get(i).cloned().flatten());
                        }
                        for i in 0..own_field_names.len() {
                            let n = &own_field_names[i];
                            if let Some(pos) = merged_names.iter().position(|x| x == n) {
                                merged_mutable[pos] = own_mutable[i];
                                merged_types[pos] = own_field_types[i].clone();
                            } else {
                                merged_names.push(n.clone());
                                merged_mutable.push(own_mutable[i]);
                                merged_types.push(own_field_types[i].clone());
                                merged_defaults.push(None);
                            }
                        }
                        field_names = merged_names;
                        mutable = merged_mutable;
                        field_types = merged_types;
                        base_field_defaults = merged_defaults;
                    }
                }
                let native_layout = if let Some(layout_ty) = layout {
                    let Some(layout_obj) = crate::ffi_extra::resolve_layout_from_expr(layout_ty)
                    else {
                        let hint = crate::types::static_type_value_from_expr(layout_ty)
                            .map(|v| crate::types::type_value_display(&v))
                            .unwrap_or_else(|| format!("{layout_ty:?}"));
                        return Err(RuntimeError::type_err(format!(
                            "struct '{name}': unknown or unsupported layout annotation `{hint}`"
                        )));
                    };
                    if !*typed {
                        return Err(RuntimeError::type_err(format!(
                            "struct '{name}': layout annotation requires `typed struct`"
                        )));
                    }
                    let tmp = StructDef {
                        display_name: crate::value::struct_display_name(name),
                        name: name.clone(),
                        base: base.clone(),
                        fields: field_names.clone(),
                        mutable_fields: mutable.clone(),
                        typed: *typed,
                        field_types: field_types.clone(),
                        field_defaults: Vec::new(),
                        type_params: type_params.clone(),
                        native_layout: None,
                        methods: HashMap::new(),
                        overloads: HashMap::new(),
                    };
                    let computed = crate::ffi_extra::apply_layout(&layout_obj, &tmp)?;
                    Some(Arc::new(computed))
                } else {
                    None
                };
                let def = Arc::new(StructDef {
                    display_name: crate::value::struct_display_name(name),
                    name: name.clone(),
                    base: base.clone(),
                    fields: field_names.clone(),
                    mutable_fields: mutable,
                    typed: *typed,
                    field_types,
                    field_defaults: Vec::new(),
                    type_params: type_params.clone(),
                    native_layout,
                    methods: HashMap::new(),
                    overloads: HashMap::new(),
                });
                self.program.struct_defs.insert(name.clone(), def);
                // 先继承基类默认值，再编译子类自身的默认表达式并按字段位置覆盖。
                let mut field_defaults: Vec<Option<Arc<FunctionObject>>> =
                    std::mem::take(&mut base_field_defaults);
                if field_defaults.len() < field_names.len() {
                    field_defaults.resize(field_names.len(), None);
                }
                for field in fields {
                    let initializer = if let Some(expr) = &field.default_expr {
                        let body = vec![LocatedStmt {
                            line: expr.loc.line,
                            column: expr.loc.column,
                            stmt: Stmt::Return(Some(expr.clone())),
                        }];
                        let params = vec![FuncParam {
                            name: "self".into(),
                            pattern: None,
                            is_variadic: false,
                            is_kwvariadic: false,
                            implicit: false,
                            type_expr: None,
                            type_strong: false,
                            default_expr: None,
                        }];
                        Some(Arc::new(self.compile_function(
                            &format!("{name}.<default:{}>", field.name),
                            &params,
                            &body,
                            CompileFnExtras {
                                return_type: None,
                                return_strong: false,
                                return_wrapper: None,
                                captured_names: HashSet::new(),
                                is_generator: false,
                                display_name: None,
                            },
                        )?))
                    } else {
                        None
                    };
                    if let Some(pos) = field_names.iter().position(|n| n == &field.name) {
                        field_defaults[pos] = initializer;
                    } else {
                        field_defaults.push(initializer);
                    }
                }
                let mut def_methods: HashMap<String, Arc<FunctionObject>> = HashMap::new();
                let mut def_overloads: HashMap<String, Vec<Arc<FunctionObject>>> = HashMap::new();
                for m in methods {
                    let full_name = if m.outside {
                        m.name.clone()
                    } else {
                        format!("{name}.{}", m.name)
                    };
                    let mut params = m.params.clone();
                    if !m.outside && params.first().is_none_or(|p| p.name != "self") {
                        params.insert(
                            0,
                            FuncParam {
                                name: "self".into(),
                                pattern: None,
                                is_variadic: false,
                                is_kwvariadic: false,
                                implicit: false,
                                type_expr: None,
                                type_strong: false,
                                default_expr: None,
                            },
                        );
                    }
                    let return_strong = m.return_strong;
                    let func = self.compile_function(
                        &full_name,
                        &params,
                        &m.body,
                        CompileFnExtras {
                            return_type: m.return_type.as_ref(),
                            return_strong,
                            return_wrapper: m.return_wrapper.clone(),
                            captured_names: HashSet::new(),
                            is_generator: m.is_generator,
                            display_name: None,
                        },
                    )?;
                    let func_rc = Arc::new(func);
                    if m.outside {
                        self.program.functions.insert(full_name, func_rc.clone());
                        def_methods.insert(m.name.clone(), func_rc);
                    } else if m.overload {
                        def_overloads
                            .entry(m.name.clone())
                            .or_default()
                            .push(func_rc);
                    } else {
                        def_methods.insert(m.name.clone(), func_rc);
                    }
                }
                if !def_methods.contains_key("__unpack__")
                    && !def_overloads.contains_key("__unpack__")
                {
                    let default_unpack = FunctionObject::new(
                        format!("{name}.__unpack__"),
                        vec![FuncParam {
                            name: "self".into(),
                            pattern: None,
                            is_variadic: false,
                            is_kwvariadic: false,
                            implicit: false,
                            type_expr: None,
                            type_strong: false,
                            default_expr: None,
                        }],
                        vec![
                            Instruction::Load("self".into()),
                            Instruction::Load("__struct_unpack__".into()),
                            Instruction::Call { argc: 1 },
                            Instruction::Ret,
                        ],
                    );
                    def_methods.insert("__unpack__".into(), Arc::new(default_unpack));
                }
                // 方法挂到类型对象；`a.b` 经 getattr 查 StructDef.methods。
                let def = self
                    .program
                    .struct_defs
                    .get_mut(name)
                    .expect("struct def inserted above");
                let def = Arc::make_mut(def);
                def.methods = def_methods;
                def.overloads = def_overloads;
                def.field_defaults = field_defaults;
                self.codegen
                    .emit(Instruction::Push(Value::type_ref(name.clone())));
                self.codegen.emit(Instruction::NewVar {
                    name: name.clone(),
                    is_const: false,
                });
                self.emit_store_name(name);
                self.maybe_register_export(*visibility, name, top_level);
            }
            Stmt::EnumDecl {
                name,
                members,
                methods,
                visibility,
            } => {
                self.gen_enum_decl(name, members, methods, *visibility, top_level)?;
            }
            Stmt::VariantDecl {
                name,
                type_params,
                cases,
                visibility,
            } => {
                self.gen_variant_decl(name, type_params, cases, *visibility, top_level);
            }
            Stmt::Import {
                path,
                path_is_string,
                alias,
            } => {
                if *path_is_string {
                    let bind = alias.clone().unwrap_or_else(|| {
                        std::path::Path::new(path)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("module")
                            .to_string()
                    });
                    self.codegen.emit(Instruction::FindModFile(path.clone()));
                    self.emit_bind_name(&bind);
                } else {
                    let parts: Vec<String> = path.split('.').map(str::to_string).collect();
                    let bind = alias
                        .clone()
                        .unwrap_or_else(|| parts.last().cloned().unwrap_or_default());
                    self.codegen.emit(Instruction::FindMod(parts));
                    self.emit_bind_name(&bind);
                }
            }
            Stmt::Use { module, items } => {
                let temp = self.codegen.fresh_temp("__use_mod");
                self.emit_load_module_ref(module);
                self.emit_store_temp(&temp);
                for item in items {
                    self.emit_load_temp(&temp);
                    self.codegen.emit(Instruction::GetAttr(item.name.clone()));
                    let bind = item.alias.clone().unwrap_or_else(|| item.name.clone());
                    self.emit_bind_name(&bind);
                }
            }
            Stmt::Throw(e) => {
                self.gen_expr(e)?;
                self.codegen.emit(Instruction::Throw);
            }
            Stmt::Try {
                body,
                catches,
                else_block,
            } => {
                self.gen_try(body, catches, else_block.as_ref(), top_level)?;
            }
            Stmt::Match {
                subject,
                cases,
                else_block,
            } => {
                self.gen_match(subject, cases, else_block.as_ref(), top_level)?;
            }
            Stmt::Del(target) => match target {
                DelTarget::Name(name) => {
                    self.codegen.emit(Instruction::DelName(name.clone()));
                }
                DelTarget::Index { object, index } => {
                    self.gen_expr(object)?;
                    self.gen_expr(index)?;
                    self.codegen.emit(Instruction::DelIndex);
                }
                DelTarget::Member { object, field } => {
                    self.gen_expr(object)?;
                    self.codegen.emit(Instruction::DelAttr(field.clone()));
                }
            },
            Stmt::With {
                context,
                alias,
                body,
            } => {
                self.gen_with(context, alias.as_ref(), body, top_level)?;
            }
            Stmt::Comment { .. } => {
                // 注释不生成任何指令。
            }
        }
        Ok(())
    }

    fn gen_apply_decorators(&mut self, decorators: &[Expr]) -> Result<()> {
        for deco in decorators.iter().rev() {
            self.gen_expr(deco)?;
            self.codegen.emit(Instruction::Call { argc: 1 });
        }
        Ok(())
    }

    fn gen_with(
        &mut self,
        context: &Expr,
        alias: Option<&DestructPattern>,
        body: &Block,
        as_value: bool,
    ) -> Result<()> {
        let runtime_scope = self.current_func.is_none();
        let ctx = self.codegen.fresh_temp("__with_ctx");
        let exc = self.codegen.fresh_temp("__with_exc");
        let entered = self.codegen.fresh_temp("__with_entered");
        self.gen_expr(context)?;
        self.emit_store_temp(&ctx);
        self.emit_load_temp(&ctx);
        self.codegen.emit(Instruction::GetAttr("__enter__".into()));
        self.codegen.emit(Instruction::Call { argc: 0 });
        self.emit_store_temp(&entered);
        let catch_dispatch = self.codegen.fresh_label();
        let success_cleanup = self.codegen.fresh_label();
        let suppressed = self.codegen.fresh_label();
        let try_end = self.codegen.fresh_label();
        // The catch path must keep the exception after leaving the with scope.
        // Declare its temporary outside that scope; the catch later only stores it.
        if runtime_scope {
            self.codegen.emit(Instruction::Push(Value::None));
            self.emit_store_temp(&exc);
        }
        // else_label → 成功清理；EndTry 会 PopTry 后再跳过来。
        self.codegen.emit(Instruction::EnterTry {
            catch_label: catch_dispatch,
            else_label: success_cleanup,
            end_label: try_end,
        });
        self.handler_stack.push(OpenHandler::With {
            ctx: ctx.clone(),
            runtime_scope,
        });
        if runtime_scope {
            self.codegen.emit(Instruction::EnterScope);
            self.block_depth += 1;
            self.block_shadows.push(HashSet::new());
        }
        // Install cleanup before binding: destructuring failure after a successful
        // __enter__ must still invoke __exit__.
        if let Some(pattern) = alias {
            self.emit_load_temp(&entered);
            self.gen_destruct_bind(pattern, true, true)?;
        }
        self.gen_block(body, as_value)?;
        if runtime_scope {
            self.block_shadows.pop();
            self.block_depth -= 1;
            self.codegen.emit(Instruction::LeaveScope);
        }
        self.codegen.emit(Instruction::EndTry);
        self.handler_stack.pop();

        self.codegen.mark_label(success_cleanup);
        self.emit_load_temp(&ctx);
        self.codegen.emit(Instruction::Push(Value::None));
        self.codegen.emit(Instruction::Load("__with_exit__".into()));
        self.codegen.emit(Instruction::Call { argc: 2 });
        self.codegen.emit(Instruction::Pop);
        self.codegen.emit(Instruction::Goto(try_end));

        self.codegen.mark_label(catch_dispatch);
        self.codegen.emit(Instruction::PushExc);
        self.emit_store_temp(&exc);
        // 先弹出本层 try，再调 __exit__ / 重抛，避免重抛再次落入同一 catch 死循环。
        self.codegen.emit(Instruction::PopTry);
        if runtime_scope {
            self.codegen.emit(Instruction::LeaveScope);
        }
        self.emit_load_temp(&ctx);
        self.emit_load_temp(&exc);
        self.codegen.emit(Instruction::Load("__with_exit__".into()));
        self.codegen.emit(Instruction::Call { argc: 2 });
        // Python context-manager semantics: a truthy __exit__ result suppresses
        // the active exception; falsy results rethrow it.
        self.codegen.emit(Instruction::GotoIf(suppressed));
        self.emit_load_temp(&exc);
        self.codegen.emit(Instruction::Throw);

        self.codegen.mark_label(suppressed);
        if as_value {
            self.codegen.emit(Instruction::Push(Value::None));
        }

        self.codegen.mark_label(try_end);
        Ok(())
    }

    fn gen_if(
        &mut self,
        cond: &Expr,
        then_block: &Block,
        elifs: &[(Expr, Block)],
        else_block: Option<&Block>,
        as_value: bool,
    ) -> Result<()> {
        let end = self.codegen.fresh_label();
        let mut next = self.codegen.fresh_label();
        self.gen_expr(cond)?;
        self.codegen.emit(Instruction::GotoIfNot(next));
        self.gen_block(then_block, as_value)?;
        self.codegen.emit(Instruction::Goto(end));
        for (elif_cond, elif_body) in elifs {
            self.codegen.mark_label(next);
            next = self.codegen.fresh_label();
            self.gen_expr(elif_cond)?;
            self.codegen.emit(Instruction::GotoIfNot(next));
            self.gen_block(elif_body, as_value)?;
            self.codegen.emit(Instruction::Goto(end));
        }
        self.codegen.mark_label(next);
        if let Some(else_b) = else_block {
            self.gen_block(else_b, as_value)?;
        } else if as_value {
            self.codegen.emit(Instruction::Push(Value::None));
        }
        self.codegen.mark_label(end);
        Ok(())
    }

    fn gen_try(
        &mut self,
        body: &Block,
        catches: &[CatchClause],
        else_block: Option<&Block>,
        as_value: bool,
    ) -> Result<()> {
        let catch_dispatch = self.codegen.fresh_label();
        let else_label = if else_block.is_some() {
            self.codegen.fresh_label()
        } else {
            0
        };
        let try_end = self.codegen.fresh_label();

        self.codegen.emit(Instruction::EnterTry {
            catch_label: catch_dispatch,
            else_label,
            end_label: try_end,
        });
        self.handler_stack.push(OpenHandler::Try);
        // 无 else 且作值时保留 body 结果；有 else 时成功路径走 else（与 Python 语义一致），body 不留值。
        self.gen_block(body, as_value && else_block.is_none())?;
        self.codegen.emit(Instruction::EndTry);
        // EndTry 已在运行时弹帧；catch 会在 body 前 PopTry。编译期栈在此收起。
        self.handler_stack.pop();

        self.codegen.mark_label(catch_dispatch);

        let mut body_labels = Vec::new();
        let mut first_wildcard: Option<usize> = None;

        for clause in catches {
            let body_lbl = self.codegen.fresh_label();
            body_labels.push(body_lbl);
            match &clause.pattern {
                CatchPattern::Wildcard => {
                    if first_wildcard.is_none() {
                        first_wildcard = Some(body_lbl);
                    }
                }
                CatchPattern::Bind {
                    type_name: Some(t), ..
                } => {
                    self.codegen.emit(Instruction::ExcMatch(t.clone()));
                    self.codegen.emit(Instruction::GotoIf(body_lbl));
                }
                CatchPattern::Bind {
                    type_name: None, ..
                } => {
                    if first_wildcard.is_none() {
                        first_wildcard = Some(body_lbl);
                    }
                }
            }
        }

        if let Some(wc) = first_wildcard {
            self.codegen.emit(Instruction::Goto(wc));
        } else {
            self.codegen.emit(Instruction::Rethrow);
        }

        for (clause, body_lbl) in catches.iter().zip(body_labels.iter()) {
            self.codegen.mark_label(*body_lbl);
            if let CatchPattern::Bind { name, .. } = &clause.pattern {
                self.codegen.emit(Instruction::PushExc);
                self.emit_bind_name(name);
            }
            // 先弹出本层 try，再跑 catch 体，避免 catch 内再抛落入同一 handler 死循环。
            self.codegen.emit(Instruction::PopTry);
            self.gen_block(&clause.body, as_value)?;
            self.codegen.emit(Instruction::Goto(try_end));
        }

        if else_label != 0 {
            self.codegen.mark_label(else_label);
            // EndTry 已 PopTry，else 不再被本层 handler 覆盖。
            if let Some(else_b) = else_block {
                self.gen_block(else_b, as_value)?;
            }
        }

        self.codegen.mark_label(try_end);
        Ok(())
    }

    fn const_int_literal(expr: &Expr) -> Option<i64> {
        match &expr.kind {
            ExprKind::Number(raw) => raw.parse::<i64>().ok(),
            ExprKind::Unary {
                op: UnaryOp::Neg,
                operand,
            } => {
                if let ExprKind::Number(raw) = &operand.kind {
                    raw.parse::<i64>().ok()?.checked_neg()
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// 识别可安全走整数直译循环的 `range(...)` 调用。
    /// 3 参形态只接受非零整数字面量步长，避免绕过 `range` 的 step=0 报错。
    fn std_range_call(&self, expr: &Expr) -> Option<(Vec<Expr>, i64)> {
        let ExprKind::Call { callee, args } = &expr.kind else {
            return None;
        };
        if args.is_empty()
            || args.len() > 3
            || args
                .iter()
                .any(|a| a.name.is_some() || a.is_splat || a.is_kwsplat)
        {
            return None;
        }
        let is_range = match &callee.kind {
            ExprKind::Member { object, field } if field == "range" => {
                matches!(
                    &object.kind,
                    ExprKind::Member { object: root, field: mid }
                        if mid == "math"
                            && matches!(&root.kind, ExprKind::Var(name) if name == "std")
                )
            }
            ExprKind::Var(name) => {
                self.std_range_aliases.contains(name)
                    && !self
                        .local_slots
                        .as_ref()
                        .is_some_and(|slots| slots.contains_key(name))
                    && !self.block_shadows.iter().any(|s| s.contains(name))
                    && !self.captured_names.contains(name)
            }
            _ => false,
        };
        if !is_range {
            return None;
        }
        let step = match args.len() {
            1 | 2 => 1,
            3 => {
                let step = Self::const_int_literal(&args[2].value)?;
                if step == 0 {
                    return None;
                }
                step
            }
            _ => return None,
        };
        let values = args.iter().map(|a| a.value.clone()).collect();
        Some((values, step))
    }

    /// 整数 range 的直接循环：隐藏计数器 + 局部槽保存循环变量，不创建迭代器。
    /// 循环体修改循环变量不影响下一次迭代（每次从计数器重新绑定）。
    fn gen_for_range_direct(
        &mut self,
        label: Option<&str>,
        name: &str,
        args: &[Expr],
        step: i64,
        body: &Block,
        else_block: Option<&Block>,
    ) -> Result<()> {
        let counter_name = self.codegen.fresh_temp("__range_counter");
        let stop_name = self.codegen.fresh_temp("__range_stop");
        let counter_slot = self.ensure_local_slot(&counter_name);
        let stop_slot = self.ensure_local_slot(&stop_name);
        if args.len() == 1 {
            self.codegen.emit(Instruction::PushSmall(0));
            self.codegen.emit(Instruction::StoreFast(counter_slot));
            self.gen_expr(&args[0])?;
        } else {
            self.gen_expr(&args[0])?;
            self.codegen.emit(Instruction::StoreFast(counter_slot));
            self.gen_expr(&args[1])?;
        }
        self.codegen.emit(Instruction::StoreFast(stop_slot));
        let bind_name = name != "_";
        let header = self.codegen.fresh_label();
        let continue_cleanup = self.codegen.fresh_label();
        let break_cleanup = self.codegen.fresh_label();
        let done = self.codegen.fresh_label();
        let end = self.codegen.fresh_label();
        if bind_name {
            self.codegen.emit(Instruction::LoadFast(counter_slot));
            self.emit_bind_name(name);
        }
        self.codegen.mark_label(header);
        self.codegen.emit(Instruction::LoadFast(counter_slot));
        self.codegen.emit(Instruction::LoadFast(stop_slot));
        self.codegen.emit(if step > 0 {
            Instruction::Lt
        } else {
            Instruction::Gt
        });
        self.codegen.emit(Instruction::GotoIfNot(done));
        if bind_name {
            self.codegen.emit(Instruction::LoadFast(counter_slot));
            self.emit_bind_name(name);
        }
        self.push_loop_context(break_cleanup, continue_cleanup, label, false, false);
        self.gen_block(body, false)?;
        self.pop_loop_context();
        if self.current_func.is_none()
            && let Some(slots) = self.local_slots.as_mut()
        {
            slots.remove(name);
        }
        self.codegen.mark_label(continue_cleanup);
        self.codegen.emit(Instruction::LoadFast(counter_slot));
        self.codegen.emit(Instruction::PushSmall(step));
        self.codegen.emit(Instruction::Add);
        self.codegen.emit(Instruction::StoreFast(counter_slot));
        self.codegen.emit(Instruction::Goto(header));
        self.codegen.mark_label(break_cleanup);
        self.codegen.emit(Instruction::Goto(end));
        self.codegen.mark_label(done);
        if let Some(else_block) = else_block {
            self.gen_block(else_block, false)?;
        }
        self.codegen.mark_label(end);
        if let Some(slots) = self.local_slots.as_mut() {
            slots.remove(&counter_name);
            slots.remove(&stop_name);
        }
        Ok(())
    }

    fn gen_for(
        &mut self,
        label: Option<&str>,
        items: &[ForItem],
        body: &Block,
        else_block: Option<&Block>,
    ) -> Result<()> {
        if items.is_empty() {
            return Err(RuntimeError::type_err("for requires at least one iterator"));
        }
        let runtime_scope = self.current_func.is_none();
        let fast_binding = if runtime_scope
            && items.len() == 1
            && items[0].pattern.is_none()
            && items[0].name != "_"
            && self
                .local_slots
                .as_ref()
                .is_none_or(|slots| !slots.contains_key(&items[0].name))
            && !self
                .block_shadows
                .iter()
                .any(|shadows| shadows.contains(&items[0].name))
            && !self.escaped_block_names.contains(&items[0].name)
        {
            Some(items[0].name.clone())
        } else {
            None
        };
        let fast_local_scope = fast_binding.is_some() && !Self::block_has_declarations(body);
        let simple_fast_binding = items.len() == 1
            && items[0].pattern.is_none()
            && (items[0].name == "_" || self.script_fast_slot(&items[0].name).is_some());
        // 顶层 for 若循环体不声明任何局部，作用域可以包住整个循环而非每轮进出；
        // 这样既保留循环变量的词法作用域，又去掉每轮 EnterScope/LeaveScope 成本。
        let hoisted_scope = runtime_scope
            && !fast_local_scope
            && simple_fast_binding
            && !Self::block_has_declarations(body);
        let per_iteration_scope = runtime_scope && !fast_local_scope && !hoisted_scope;
        if fast_local_scope && let Some(name) = fast_binding.as_ref() {
            let _ = self.ensure_local_slot(name);
        }
        if items.len() == 1
            && items[0].pattern.is_none()
            && (self.current_func.is_some() || fast_local_scope)
            && let Some((args, step)) = self.std_range_call(&items[0].iterable)
        {
            return self.gen_for_range_direct(label, &items[0].name, &args, step, body, else_block);
        }
        self.gen_for_iter_setup(items)?;
        if hoisted_scope {
            self.codegen.emit(Instruction::EnterScope);
            self.block_depth += 1;
            self.block_shadows.push(HashSet::new());
        }
        let start = self.codegen.fresh_label();
        let continue_cleanup = self.codegen.fresh_label();
        let break_cleanup = self.codegen.fresh_label();
        let exhausted = self.codegen.fresh_label();
        let end = self.codegen.fresh_label();
        self.codegen.mark_label(start);
        self.codegen.emit(Instruction::IterNext);
        self.codegen.emit(Instruction::GotoIfNot(exhausted));
        // A loop body is a fresh lexical scope on every iteration. Besides making
        // the iterator binding local, this lets immutable declarations in the body
        // be initialized again on the next iteration without becoming globals.
        if per_iteration_scope {
            self.codegen.emit(Instruction::EnterScope);
            self.block_depth += 1;
            self.block_shadows.push(HashSet::new());
        }
        self.gen_for_iter_bind(items)?;
        self.push_loop_context(break_cleanup, continue_cleanup, label, false, true);
        self.gen_block(body, false)?;
        self.pop_loop_context();
        if fast_local_scope
            && let Some(name) = fast_binding.as_ref()
            && let Some(slots) = self.local_slots.as_mut()
        {
            slots.remove(name);
        }
        if per_iteration_scope {
            self.block_shadows.pop();
            self.block_depth -= 1;
        }
        self.codegen.mark_label(continue_cleanup);
        if per_iteration_scope {
            self.codegen.emit(Instruction::LeaveScope);
        }
        self.codegen.emit(Instruction::Goto(start));
        self.codegen.mark_label(break_cleanup);
        if runtime_scope {
            self.codegen.emit(Instruction::LeaveScope);
        }
        self.codegen.emit(Instruction::IterEnd);
        self.codegen.emit(Instruction::Goto(end));
        self.codegen.mark_label(exhausted);
        self.codegen.emit(Instruction::IterEnd);
        if hoisted_scope {
            self.codegen.emit(Instruction::LeaveScope);
            self.block_shadows.pop();
            self.block_depth -= 1;
        }
        if let Some(else_block) = else_block {
            self.gen_block(else_block, false)?;
        }
        self.codegen.mark_label(end);
        Ok(())
    }

    pub(super) fn gen_for_iter_setup(&mut self, items: &[ForItem]) -> Result<()> {
        if items.len() == 1 {
            self.gen_expr(&items[0].iterable)?;
            self.codegen.emit(Instruction::IterNew);
            return Ok(());
        }
        for item in items {
            self.gen_expr(&item.iterable)?;
        }
        self.codegen.emit(Instruction::Load("__zip_iter__".into()));
        self.codegen.emit(Instruction::Call { argc: items.len() });
        self.codegen.emit(Instruction::IterNew);
        Ok(())
    }

    pub(super) fn gen_for_iter_bind(&mut self, items: &[ForItem]) -> Result<()> {
        if items.len() == 1 {
            if let Some(pattern) = &items[0].pattern {
                self.gen_destruct_bind(pattern, true, true)?;
            } else if items[0].name == "_" {
                self.codegen.emit(Instruction::Pop);
            } else {
                self.emit_bind_name(&items[0].name);
            }
            return Ok(());
        }
        let tuple_name = self.codegen.fresh_temp("__zip_tuple");
        self.emit_store_temp(&tuple_name);
        for (i, item) in items.iter().enumerate() {
            self.emit_load_temp(&tuple_name);
            self.codegen.emit(Instruction::PushSmall(i as i64));
            self.codegen.emit(Instruction::Index);
            if let Some(pattern) = &item.pattern {
                self.gen_destruct_bind(pattern, true, true)?;
            } else if item.name == "_" {
                self.codegen.emit(Instruction::Pop);
            } else {
                self.emit_bind_name(&item.name);
            }
        }
        Ok(())
    }

    pub(super) fn gen_slice_bound(&mut self, bound: Option<&Expr>) -> Result<()> {
        if let Some(expr) = bound {
            self.gen_expr(expr)?;
        } else {
            self.codegen.emit(Instruction::Push(Value::None));
        }
        Ok(())
    }
}
