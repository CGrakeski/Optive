//! select/par/go/suspend、推导式与生成器表达式生成。

use super::*;

impl Generator {
    pub(super) fn gen_go_operand(&mut self, operand: &Expr) -> Result<()> {
        if let ExprKind::Call { callee, args } = &operand.kind {
            let has_named = args.iter().any(|a| a.name.is_some());
            let has_kwsplat = args.iter().any(|a| a.is_kwsplat);
            let has_splat = args.iter().any(|a| a.is_splat);
            if !has_named && !has_kwsplat && !has_splat {
                for a in args {
                    self.gen_expr(&a.value)?;
                }
                self.gen_expr(callee)?;
                self.codegen.emit(Instruction::GoCall(args.len()));
                return Ok(());
            }
            self.gen_call_args_and_kwargs(args)?;
            self.gen_expr(callee)?;
            self.codegen.emit(Instruction::GoCallEx);
            return Ok(());
        }
        // 非调用：求值后包装为已完成 Task。
        self.gen_expr(operand)?;
        self.codegen.emit(Instruction::GoValue);
        Ok(())
    }

    /// `par for (x in xs) { body }` → `std.async.par_map(xs, do(x) { body })`
    /// 多个迭代器时先 `__zip_iter__`，再在回调里按元组下标解包。
    pub(super) fn gen_par_for(&mut self, items: &[ForItem], body: &Block) -> Result<()> {
        if items.is_empty() {
            return Err(RuntimeError::type_err(
                "par for requires at least one iterator",
            ));
        }
        let bound: HashSet<String> = items.iter().flat_map(ForItem::bound_names).collect();
        Self::check_par_no_shared_assign(body, &bound)?;

        let loc = items[0].iterable.loc;
        let (iterable, params, do_body) = if items.len() == 1 {
            let params = vec![FuncParam {
                name: items[0].name.clone(),
                pattern: items[0].pattern.clone(),
                is_variadic: false,
                is_kwvariadic: false,
                implicit: false,
                type_expr: None,
                type_strong: false,
                default_expr: None,
            }];
            (items[0].iterable.clone(), params, body.clone())
        } else {
            let zip_args: Vec<CallArg> = items
                .iter()
                .map(|item| CallArg {
                    name: None,
                    is_splat: false,
                    is_kwsplat: false,
                    value: item.iterable.clone(),
                })
                .collect();
            let iterable = Expr::new(
                loc,
                ExprKind::Call {
                    callee: Box::new(Expr::new(loc, ExprKind::Var("__zip_iter__".into()))),
                    args: zip_args,
                },
            );
            let zip_name = "__par_zip".to_string();
            let mut prefix = Vec::new();
            for (i, item) in items.iter().enumerate() {
                if item.name == "_" {
                    continue;
                }
                let init = Expr::new(
                    loc,
                    ExprKind::Index {
                        object: Box::new(Expr::new(loc, ExprKind::Var(zip_name.clone()))),
                        index: Box::new(Expr::new(loc, ExprKind::Number(i.to_string()))),
                    },
                );
                prefix.push(LocatedStmt {
                    line: loc.line,
                    column: loc.column,
                    stmt: if let Some(pattern) = &item.pattern {
                        Stmt::DestructDecl {
                            visibility: Visibility::Default,
                            is_const: false,
                            is_var: false,
                            pattern: pattern.clone(),
                            init,
                        }
                    } else {
                        Stmt::VarDecl {
                            visibility: Visibility::Default,
                            is_const: false,
                            is_var: false,
                            name: item.name.clone(),
                            type_expr: None,
                            type_strong: false,
                            init: Some(init),
                        }
                    },
                });
            }
            prefix.extend(body.iter().cloned());
            let params = vec![FuncParam {
                name: zip_name,
                pattern: None,
                is_variadic: false,
                is_kwvariadic: false,
                implicit: false,
                type_expr: None,
                type_strong: false,
                default_expr: None,
            }];
            (iterable, params, prefix)
        };
        let do_fn = Expr::new(
            loc,
            ExprKind::DoFunc {
                params,
                return_type: None,
                return_strong: false,
                return_wrapper: None,
                body: do_body,
            },
        );
        let call = Self::make_std_async_call(loc, "par_map", vec![iterable, do_fn]);
        self.gen_expr(&call)
    }

    /// `par { e1; e2 }` → `std.async.gather([go e1, go e2, ...])`
    pub(super) fn gen_par_block(&mut self, exprs: &[Expr]) -> Result<()> {
        if exprs.is_empty() {
            return Err(RuntimeError::type_err(
                "par block requires at least one expression",
            ));
        }
        let empty = HashSet::new();
        for e in exprs {
            // 把单表达式包成块检查赋值（`par { x = 1 }` 非法跨任务写）
            let stub = vec![LocatedStmt {
                line: e.loc.line,
                column: e.loc.column,
                stmt: Stmt::Expr(e.clone()),
            }];
            Self::check_par_no_shared_assign(&stub, &empty)?;
        }
        let loc = exprs[0].loc;
        let go_elems: Vec<Expr> = exprs
            .iter()
            .map(|e| {
                Expr::new(
                    e.loc,
                    ExprKind::Go {
                        operand: Box::new(e.clone()),
                    },
                )
            })
            .collect();
        let list = Expr::new(loc, ExprKind::List(go_elems));
        let call = Self::make_std_async_call(loc, "gather", vec![list]);
        self.gen_expr(&call)
    }

    fn make_std_async_call(loc: SourceLoc, name: &str, args: Vec<Expr>) -> Expr {
        let std_async = Expr::new(
            loc,
            ExprKind::Member {
                object: Box::new(Expr::new(
                    loc,
                    ExprKind::Member {
                        object: Box::new(Expr::new(loc, ExprKind::Var("std".into()))),
                        field: "async".into(),
                    },
                )),
                field: name.into(),
            },
        );
        Expr::new(
            loc,
            ExprKind::Call {
                callee: Box::new(std_async),
                args: args
                    .into_iter()
                    .map(|value| CallArg {
                        name: None,
                        is_splat: false,
                        is_kwsplat: false,
                        value,
                    })
                    .collect(),
            },
        )
    }

    /// 禁止 `par` 体对封闭作用域名字赋值（裸共享可变）。
    fn check_par_no_shared_assign(body: &Block, bound: &HashSet<String>) -> Result<()> {
        let mut assigned = HashSet::new();
        collect_assigned_names(body, &mut assigned);
        let free: HashSet<String> = free_vars::free_vars_in_block(body, bound)
            .into_iter()
            .collect();
        if let Some(name) = assigned.intersection(&free).next() {
            return Err(RuntimeError::msg(format!(
                "cannot assign to '{name}' across par/go tasks; use Mutex / Channel / Atomic"
            )));
        }
        Ok(())
    }

    pub(super) fn gen_select(
        &mut self,
        cases: &[SelectCase],
        else_block: Option<&Block>,
    ) -> Result<()> {
        let end = self.codegen.fresh_label();
        let start = self.codegen.fresh_label();
        let idx_tmp = self.codegen.fresh_temp("__sel_idx");

        // 预处理 sleep 截止时间。
        let mut sleep_temps: Vec<Option<String>> = Vec::with_capacity(cases.len());
        for case in cases {
            if let Some(secs) = select_sleep_seconds_expr(&case.event) {
                let tmp = self.codegen.fresh_temp("__sel_deadline");
                self.gen_expr(secs)?;
                self.codegen.emit(Instruction::MakeDeadline);
                self.emit_store_temp(&tmp);
                sleep_temps.push(Some(tmp));
            } else {
                sleep_temps.push(None);
            }
        }

        // 每轮打乱 case 次序再 poll（多就绪公平）。
        self.codegen.mark_label(start);
        self.codegen.emit(Instruction::SelectBegin(cases.len()));
        let attempt = self.codegen.fresh_label();
        self.codegen.mark_label(attempt);
        self.codegen.emit(Instruction::SelectNextIndex);
        self.emit_store_temp(&idx_tmp);
        self.emit_load_temp(&idx_tmp);
        self.codegen
            .emit(Instruction::Push(Value::Num(Num::Small(-1))));
        self.codegen.emit(Instruction::Eq);
        let have_case = self.codegen.fresh_label();
        self.codegen.emit(Instruction::GotoIfNot(have_case));

        // 本轮次序已耗尽且无一就绪。
        if let Some(else_b) = else_block {
            self.emit_select_idle(&sleep_temps);
            // 再公平 poll 一轮；仍无则 else
            self.codegen.emit(Instruction::SelectBegin(cases.len()));
            let attempt2 = self.codegen.fresh_label();
            self.codegen.mark_label(attempt2);
            self.codegen.emit(Instruction::SelectNextIndex);
            self.emit_store_temp(&idx_tmp);
            self.emit_load_temp(&idx_tmp);
            self.codegen
                .emit(Instruction::Push(Value::Num(Num::Small(-1))));
            self.codegen.emit(Instruction::Eq);
            let have_case2 = self.codegen.fresh_label();
            self.codegen.emit(Instruction::GotoIfNot(have_case2));
            self.gen_block(else_b, true)?;
            self.codegen.emit(Instruction::Goto(end));
            self.codegen.mark_label(have_case2);
            self.gen_select_dispatch_cases(cases, &sleep_temps, &idx_tmp, attempt2, end)?;
        } else {
            self.emit_select_idle(&sleep_temps);
            self.codegen.emit(Instruction::Goto(start));
        }

        self.codegen.mark_label(have_case);
        self.gen_select_dispatch_cases(cases, &sleep_temps, &idx_tmp, attempt, end)?;
        self.codegen.mark_label(end);
        Ok(())
    }

    /// 按 `idx_tmp` 中的 case 下标 poll；未就绪则跳回 `attempt`。
    fn gen_select_dispatch_cases(
        &mut self,
        cases: &[SelectCase],
        sleep_temps: &[Option<String>],
        idx_tmp: &str,
        attempt: usize,
        end: usize,
    ) -> Result<()> {
        for (i, case) in cases.iter().enumerate() {
            let next = self.codegen.fresh_label();
            self.emit_load_temp(idx_tmp);
            self.codegen
                .emit(Instruction::Push(Value::Num(Num::Small(i as i64))));
            self.codegen.emit(Instruction::Eq);
            self.codegen.emit(Instruction::GotoIfNot(next));
            self.gen_select_poll(&case.event, sleep_temps[i].as_deref())?;
            self.codegen.emit(Instruction::GotoIfNot(attempt));
            if let Some(name) = &case.bind {
                if name == "_" {
                    self.codegen.emit(Instruction::Pop);
                } else {
                    self.emit_bind_name(name);
                }
            } else {
                self.codegen.emit(Instruction::Pop);
            }
            self.gen_block(&case.body, true)?;
            self.codegen.emit(Instruction::Goto(end));
            self.codegen.mark_label(next);
        }
        self.codegen.emit(Instruction::Goto(attempt));
        Ok(())
    }

    /// 表达式位置的 `suspend`：指令本身不压值，补 `none` 满足「expr 留 1 值」契约，
    /// 供语句层 `Pop` / 表达式位消费。勿用于 select 空转让步。
    pub(super) fn emit_suspend_expr(&mut self) {
        self.codegen.emit(Instruction::Suspend);
        self.codegen.emit(Instruction::Push(Value::None));
    }

    /// 控制流位置的裸挂起（select idle 等）：不压值，后继不得假定栈顶有结果。
    fn emit_suspend_idle(&mut self) {
        self.codegen.emit(Instruction::Suspend);
    }

    /// 有 sleep case 时用 SelectIdle（睡到最近截止 + 调度让出），避免 task 上 Suspend 永久挂起饿死 tick。
    /// 无 sleep 时仍 Suspend，让通道等待能调度其它 fiber。
    fn emit_select_idle(&mut self, sleep_temps: &[Option<String>]) {
        let deadlines: Vec<&String> = sleep_temps.iter().filter_map(|t| t.as_ref()).collect();
        if deadlines.is_empty() {
            self.emit_suspend_idle();
            return;
        }
        for tmp in &deadlines {
            self.emit_load_temp(tmp);
        }
        self.codegen.emit(Instruction::SelectIdle(deadlines.len()));
    }

    fn gen_select_poll(&mut self, event: &Expr, sleep_tmp: Option<&str>) -> Result<()> {
        if let Some(tmp) = sleep_tmp {
            self.emit_load_temp(tmp);
            self.codegen.emit(Instruction::SelectPollDeadline);
            return Ok(());
        }
        match &event.kind {
            ExprKind::Await { operand } => {
                self.gen_expr(operand)?;
                self.codegen.emit(Instruction::SelectPollTask);
                Ok(())
            }
            ExprKind::Call { callee, args } => {
                if let ExprKind::Member { object, field } = &callee.kind {
                    if field == "recv" && args.is_empty() {
                        self.gen_expr(object)?;
                        self.codegen.emit(Instruction::SelectTryRecv);
                        return Ok(());
                    }
                    if field == "send" && args.len() == 1 {
                        self.gen_expr(object)?;
                        self.gen_expr(&args[0].value)?;
                        self.codegen.emit(Instruction::SelectTrySend);
                        return Ok(());
                    }
                }
                Err(RuntimeError::msg(
                    "select case event must be ch.recv(), ch.send(v), await t, or sleep(...)",
                ))
            }
            _ => Err(RuntimeError::msg(
                "select case event must be ch.recv(), ch.send(v), await t, or sleep(...)",
            )),
        }
    }

    pub(super) fn gen_list_comp(
        &mut self,
        elem: &Expr,
        items: &[ForItem],
        guards: &[Expr],
    ) -> Result<()> {
        self.gen_collection_comp(CompKind::List, Some(elem), None, None, items, guards)
    }

    pub(super) fn gen_set_comp(
        &mut self,
        elem: &Expr,
        items: &[ForItem],
        guards: &[Expr],
    ) -> Result<()> {
        self.gen_collection_comp(CompKind::Set, Some(elem), None, None, items, guards)
    }

    pub(super) fn gen_dict_comp(
        &mut self,
        key: &Expr,
        value: &Expr,
        items: &[ForItem],
        guards: &[Expr],
    ) -> Result<()> {
        self.gen_collection_comp(CompKind::Dict, None, Some(key), Some(value), items, guards)
    }

    fn gen_collection_comp(
        &mut self,
        kind: CompKind,
        elem: Option<&Expr>,
        key: Option<&Expr>,
        value: Option<&Expr>,
        items: &[ForItem],
        guards: &[Expr],
    ) -> Result<()> {
        if items.is_empty() {
            return Err(RuntimeError::type_err("comprehension requires for clause"));
        }
        let result_name = self.codegen.fresh_temp(match kind {
            CompKind::List => "__list_comp_result",
            CompKind::Set => "__set_comp_result",
            CompKind::Dict => "__dict_comp_result",
        });

        match kind {
            CompKind::List => self.codegen.emit(Instruction::VecNew(0)),
            CompKind::Set => self.codegen.emit(Instruction::SetNew(0)),
            CompKind::Dict => self.codegen.emit(Instruction::DictNew(0)),
        };
        self.emit_store_temp(&result_name);

        self.gen_for_iter_setup(items)?;
        let start = self.codegen.fresh_label();
        let end = self.codegen.fresh_label();
        let next = self.codegen.fresh_label();
        self.codegen.mark_label(start);
        self.codegen.emit(Instruction::IterNext);
        self.codegen.emit(Instruction::GotoIfNot(end));
        let runtime_scope = self.current_func.is_none();
        if runtime_scope {
            self.codegen.emit(Instruction::EnterScope);
            self.block_depth += 1;
            self.block_shadows.push(HashSet::new());
        }
        self.gen_for_iter_bind(items)?;

        for guard in guards {
            self.gen_expr(guard)?;
            self.codegen.emit(Instruction::GotoIfNot(next));
        }

        self.emit_load_temp(&result_name);
        match kind {
            CompKind::List => {
                let e = elem.ok_or_else(|| {
                    RuntimeError::msg("internal: list comprehension missing element")
                })?;
                self.gen_expr(e)?;
                self.codegen.emit(Instruction::ListAppend);
            }
            CompKind::Set => {
                let e = elem.ok_or_else(|| {
                    RuntimeError::msg("internal: set comprehension missing element")
                })?;
                self.gen_expr(e)?;
                self.codegen.emit(Instruction::SetAdd);
            }
            CompKind::Dict => {
                let k = key
                    .ok_or_else(|| RuntimeError::msg("internal: dict comprehension missing key"))?;
                let v = value.ok_or_else(|| {
                    RuntimeError::msg("internal: dict comprehension missing value")
                })?;
                self.gen_expr(k)?;
                self.gen_expr(v)?;
                self.codegen.emit(Instruction::DictSet);
            }
        }
        // ListAppend/SetAdd/DictSet mutate the shared result container in place.
        // Their stack result is the same binding already held in `result_name`;
        // storing it again on every iteration only adds a name/slot write.
        self.codegen.emit(Instruction::Pop);
        self.codegen.mark_label(next);
        if runtime_scope {
            self.codegen.emit(Instruction::LeaveScope);
            self.block_shadows.pop();
            self.block_depth -= 1;
        }
        self.codegen.emit(Instruction::Goto(start));
        self.codegen.mark_label(end);
        self.codegen.emit(Instruction::IterEnd);
        self.emit_load_temp(&result_name);
        Ok(())
    }

    pub(super) fn gen_generator_exp(
        &mut self,
        elem: &Expr,
        items: &[ForItem],
        guards: &[Expr],
    ) -> Result<()> {
        if items.is_empty() {
            return Err(RuntimeError::type_err(
                "generator expression requires for clause",
            ));
        }

        // 源可迭代对象（多路时 zip）。
        if items.len() == 1 {
            self.gen_expr(&items[0].iterable)?;
        } else {
            for item in items {
                self.gen_expr(&item.iterable)?;
            }
            self.codegen.emit(Instruction::Load("__zip_iter__".into()));
            self.codegen.emit(Instruction::Call { argc: items.len() });
        }

        let params: Vec<FuncParam> = items
            .iter()
            .map(|it| FuncParam {
                name: it.name.clone(),
                pattern: it.pattern.clone(),
                is_variadic: false,
                is_kwvariadic: false,
                implicit: false,
                type_expr: None,
                type_strong: false,
                default_expr: None,
            })
            .collect();
        let param_names: HashSet<String> = params.iter().flat_map(FuncParam::bound_names).collect();

        // 只捕获词法局部；模块级名字在内层用 LoadGlobal / module_env。
        let elem_free: Vec<String> = free_vars::free_vars_in_expr(elem, &param_names)
            .into_iter()
            .filter(|n| self.is_enclosing_local(n))
            .collect();
        let elem_body = vec![LocatedStmt {
            line: 0,
            column: 1,
            stmt: Stmt::Return(Some(elem.clone())),
        }];
        let elem_fn = self.compile_function(
            "<genexpr>",
            &params,
            &elem_body,
            CompileFnExtras {
                return_type: None,
                return_strong: false,
                return_wrapper: None,
                captured_names: elem_free.iter().cloned().collect(),
                is_generator: false,
                display_name: None,
            },
        )?;
        self.codegen
            .emit(Instruction::Push(Value::Function(Arc::new(elem_fn))));
        self.emit_closure_capture(&elem_free);

        for guard in guards {
            let g_free: Vec<String> = free_vars::free_vars_in_expr(guard, &param_names)
                .into_iter()
                .filter(|n| self.is_enclosing_local(n))
                .collect();
            let g_body = vec![LocatedStmt {
                line: 0,
                column: 1,
                stmt: Stmt::Return(Some(guard.clone())),
            }];
            let g_fn = self.compile_function(
                "<genexpr_guard>",
                &params,
                &g_body,
                CompileFnExtras {
                    return_type: None,
                    return_strong: false,
                    return_wrapper: None,
                    captured_names: g_free.iter().cloned().collect(),
                    is_generator: false,
                    display_name: None,
                },
            )?;
            self.codegen
                .emit(Instruction::Push(Value::Function(Arc::new(g_fn))));
            self.emit_closure_capture(&g_free);
        }
        self.codegen.emit(Instruction::VecNew(guards.len()));

        self.codegen
            .emit(Instruction::Load("__make_genexpr__".into()));
        self.codegen.emit(Instruction::Call { argc: 3 });
        Ok(())
    }
}
