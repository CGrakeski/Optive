//! match 与解构模式测试/绑定。

use super::*;

impl Generator {
    pub(super) fn gen_match(
        &mut self,
        subject: &Expr,
        cases: &[MatchCase],
        else_block: Option<&Block>,
        as_value: bool,
    ) -> Result<()> {
        let temp = self.codegen.fresh_temp("__match");
        self.gen_expr(subject)?;
        self.emit_store_temp(&temp);

        let end = self.codegen.fresh_label();
        let mut next_case = self.codegen.fresh_label();

        for case in cases {
            self.codegen.mark_label(next_case);
            next_case = self.codegen.fresh_label();
            self.gen_match_case(&temp, &case.pattern, &case.body, next_case, end, as_value)?;
        }
        self.codegen.mark_label(next_case);

        if let Some(else_b) = else_block {
            self.gen_block(else_b, as_value)?;
        } else if as_value {
            self.codegen.emit(Instruction::Push(Value::None));
        }
        self.codegen.mark_label(end);
        Ok(())
    }

    fn gen_match_case(
        &mut self,
        temp: &str,
        pattern: &Pattern,
        body: &Block,
        fail_label: usize,
        end_label: usize,
        as_value: bool,
    ) -> Result<()> {
        if let Pattern::Or(alts) = pattern {
            let mut body_labels = Vec::new();
            for alt in alts {
                let body_lbl = self.codegen.fresh_label();
                body_labels.push(body_lbl);
                let alt_fail = self.codegen.fresh_label();
                self.gen_match_pattern_test(temp, alt, &[], alt_fail)?;
                self.codegen.emit(Instruction::Goto(body_lbl));
                self.codegen.mark_label(alt_fail);
            }
            self.codegen.emit(Instruction::Goto(fail_label));
            for (alt, body_lbl) in alts.iter().zip(body_labels.iter()) {
                self.codegen.mark_label(*body_lbl);
                self.gen_match_pattern_bindings(temp, alt, &[])?;
                self.gen_block(body, as_value)?;
                self.codegen.emit(Instruction::Goto(end_label));
            }
            return Ok(());
        }

        let body_lbl = self.codegen.fresh_label();
        self.gen_match_pattern_test(temp, pattern, &[], fail_label)?;
        self.codegen.emit(Instruction::Goto(body_lbl));
        self.codegen.mark_label(body_lbl);
        self.gen_match_pattern_bindings(temp, pattern, &[])?;
        self.gen_block(body, as_value)?;
        self.codegen.emit(Instruction::Goto(end_label));
        Ok(())
    }

    fn gen_match_pattern_test(
        &mut self,
        temp: &str,
        pattern: &Pattern,
        path: &[usize],
        fail_label: usize,
    ) -> Result<()> {
        match pattern {
            Pattern::Destruct(pattern) => {
                self.emit_load_match_at(temp, path);
                let source = self.codegen.fresh_temp("__match_destruct_source");
                self.emit_store_temp(&source);
                self.gen_match_destruct_test(pattern, &source, temp, path, fail_label)?;
            }
            Pattern::Value(expr) => {
                self.emit_load_match_at(temp, path);
                self.gen_expr(expr)?;
                self.codegen.emit(Instruction::MatchEq);
                self.codegen.emit(Instruction::GotoIfNot(fail_label));
            }
            Pattern::Bind(_) => {}
            Pattern::List(elems) | Pattern::Tuple(elems) => {
                self.emit_load_match_at(temp, path);
                self.codegen.emit(Instruction::IsList);
                self.codegen.emit(Instruction::GotoIfNot(fail_label));
                self.emit_load_match_at(temp, path);
                self.codegen.emit(Instruction::ListLen);
                self.codegen
                    .emit(Instruction::PushSmall(elems.len() as i64));
                self.codegen.emit(Instruction::Eq);
                self.codegen.emit(Instruction::GotoIfNot(fail_label));
                for (i, elem) in elems.iter().enumerate() {
                    let mut child_path = path.to_vec();
                    child_path.push(i);
                    self.gen_match_pattern_elem_test(temp, elem, &child_path, fail_label)?;
                }
            }
            Pattern::Struct { type_name, .. } => {
                self.emit_load_match_at(temp, path);
                self.codegen
                    .emit(Instruction::IsInstance(type_name.clone()));
                self.codegen.emit(Instruction::GotoIfNot(fail_label));
            }
            Pattern::Or(_) => {
                return Err(RuntimeError::msg("or pattern in test"));
            }
            Pattern::Call { type_name, args } => {
                self.gen_match_call_pattern_test(temp, path, type_name, args, fail_label)?;
            }
        }
        Ok(())
    }

    fn match_binding_temp(temp: &str, path: &[usize], name: &str) -> String {
        format!(
            "{temp}__binding_{}_{}",
            path.iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join("_"),
            name
        )
    }

    fn gen_match_destruct_test(
        &mut self,
        pattern: &DestructPattern,
        source: &str,
        owner: &str,
        path: &[usize],
        fail: usize,
    ) -> Result<()> {
        match pattern {
            DestructPattern::Name(name) => {
                self.emit_load_temp(source);
                self.emit_store_temp(&Self::match_binding_temp(owner, path, name));
            }
            DestructPattern::Discard => {}
            DestructPattern::Tuple(items) | DestructPattern::List(items) => {
                let (before, rest, after) = split_destruct_elems(items)?;
                self.emit_load_temp(source);
                self.codegen.emit(Instruction::IsList);
                self.codegen.emit(Instruction::GotoIfNot(fail));
                self.emit_load_temp(source);
                self.codegen.emit(Instruction::ListLen);
                self.codegen
                    .emit(Instruction::PushSmall((before.len() + after.len()) as i64));
                self.codegen.emit(if rest.is_some() {
                    Instruction::Ge
                } else {
                    Instruction::Eq
                });
                self.codegen.emit(Instruction::GotoIfNot(fail));
                for (index, child) in before.iter().enumerate() {
                    self.emit_load_temp(source);
                    self.codegen.emit(Instruction::PushSmall(index as i64));
                    self.codegen.emit(Instruction::Index);
                    let value = self.codegen.fresh_temp("__match_child");
                    self.emit_store_temp(&value);
                    self.gen_match_destruct_test(child, &value, owner, path, fail)?;
                }
                for (index, child) in after.iter().enumerate() {
                    self.emit_load_temp(source);
                    self.codegen
                        .emit(Instruction::PushSmall(-((after.len() - index) as i64)));
                    self.codegen.emit(Instruction::Index);
                    let value = self.codegen.fresh_temp("__match_child");
                    self.emit_store_temp(&value);
                    self.gen_match_destruct_test(child, &value, owner, path, fail)?;
                }
                if let Some(DestructElem::Rest(name)) = rest {
                    self.emit_load_temp(source);
                    self.codegen
                        .emit(Instruction::PushSmall(before.len() as i64));
                    if after.is_empty() {
                        self.codegen.emit(Instruction::Push(Value::None));
                    } else {
                        self.codegen
                            .emit(Instruction::PushSmall(-(after.len() as i64)));
                    }
                    self.codegen.emit(Instruction::Push(Value::None));
                    self.codegen.emit(Instruction::SliceGet);
                    self.codegen.emit(Instruction::Load("list".into()));
                    self.codegen.emit(Instruction::Call { argc: 1 });
                    self.emit_store_temp(&Self::match_binding_temp(owner, path, name));
                }
            }
            DestructPattern::Dict { entries, rest } => {
                self.emit_load_temp(source);
                self.codegen
                    .emit(Instruction::Load("__can_unpack__".into()));
                self.codegen.emit(Instruction::Call { argc: 1 });
                self.codegen.emit(Instruction::GotoIfNot(fail));
                self.emit_load_temp(source);
                self.codegen
                    .emit(Instruction::Load("__unpack_view__".into()));
                self.codegen.emit(Instruction::Call { argc: 1 });
                let view = self.codegen.fresh_temp("__match_view");
                self.emit_store_temp(&view);
                for entry in entries {
                    self.emit_load_temp(&view);
                    self.codegen
                        .emit(Instruction::Push(Value::Text(entry.key.clone())));
                    self.codegen
                        .emit(Instruction::Load("__unpack_optional__".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                    let option = self.codegen.fresh_temp("__match_option");
                    self.emit_store_temp(&option);
                    self.emit_load_temp(&option);
                    self.codegen.emit(Instruction::PushSmall(0));
                    self.codegen.emit(Instruction::Index);
                    if let Some(default) = &entry.default {
                        let absent = self.codegen.fresh_label();
                        let ready = self.codegen.fresh_label();
                        self.codegen.emit(Instruction::GotoIfNot(absent));
                        self.emit_load_temp(&option);
                        self.codegen.emit(Instruction::PushSmall(1));
                        self.codegen.emit(Instruction::Index);
                        self.codegen.emit(Instruction::Goto(ready));
                        self.codegen.mark_label(absent);
                        self.gen_expr(default)?;
                        self.codegen.mark_label(ready);
                    } else {
                        self.codegen.emit(Instruction::GotoIfNot(fail));
                        self.emit_load_temp(&option);
                        self.codegen.emit(Instruction::PushSmall(1));
                        self.codegen.emit(Instruction::Index);
                    }
                    self.emit_store_temp(&Self::match_binding_temp(owner, path, &entry.binding));
                }
                if let Some(name) = rest {
                    self.emit_load_temp(&view);
                    for entry in entries {
                        self.codegen
                            .emit(Instruction::Push(Value::Text(entry.key.clone())));
                    }
                    self.codegen.emit(Instruction::VecNew(entries.len()));
                    self.codegen
                        .emit(Instruction::Load("__unpack_rest__".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                    self.emit_store_temp(&Self::match_binding_temp(owner, path, name));
                }
            }
        }
        Ok(())
    }

    fn resolve_match_type_name(&self, type_name: &str) -> String {
        if self.program.struct_defs.contains_key(type_name)
            || self.program.variant_defs.contains_key(type_name)
        {
            return type_name.to_string();
        }
        if let Some((vname, cname)) = type_name.rsplit_once('.') {
            // 导入方 compile unit 没有 variant_defs，仍按内部 case-struct 名匹配。
            let canonical = if !self.program.variant_defs.contains_key(vname)
                && matches!(vname, "Result" | "Option" | "Either")
            {
                format!("std.variants.{vname}")
            } else {
                vname.to_string()
            };
            return crate::enum_variant::case_struct_name(&canonical, cname);
        }
        type_name.to_string()
    }

    fn gen_match_call_pattern_test(
        &mut self,
        temp: &str,
        path: &[usize],
        type_name: &str,
        args: &[Pattern],
        fail_label: usize,
    ) -> Result<()> {
        if self.program.variant_defs.contains_key(type_name) {
            self.emit_load_match_at(temp, path);
            self.codegen
                .emit(Instruction::Push(Value::type_ref(type_name.to_string())));
            self.codegen
                .emit(Instruction::Load("__variant_is__".into()));
            self.codegen.emit(Instruction::Call { argc: 2 });
            self.codegen.emit(Instruction::GotoIfNot(fail_label));
            if let Some(inner) = args.first() {
                let payload_temp = Self::match_binding_temp(temp, path, "__payload");
                self.emit_load_match_at(temp, path);
                self.codegen
                    .emit(Instruction::Load("__variant_payload__".into()));
                self.codegen.emit(Instruction::Call { argc: 1 });
                self.emit_store_temp(&payload_temp);
                self.gen_match_pattern_test(&payload_temp, inner, &[], fail_label)?;
            }
            return Ok(());
        }
        let resolved = self.resolve_match_type_name(type_name);
        self.emit_load_match_at(temp, path);
        self.codegen.emit(Instruction::IsInstance(resolved.clone()));
        self.codegen.emit(Instruction::GotoIfNot(fail_label));
        if let Some(sdef) = self.program.struct_defs.get(&resolved).cloned() {
            let field_names = sdef.fields.clone();
            if args.len() != field_names.len() {
                return Err(RuntimeError::value_err("case pattern arity mismatch"));
            }
            for (i, arg) in args.iter().enumerate() {
                match arg {
                    Pattern::Bind(_) => {}
                    other => {
                        let fname = &field_names[i];
                        let field_temp =
                            Self::match_binding_temp(temp, path, &format!("__field_{i}"));
                        self.emit_load_match_at(temp, path);
                        self.codegen.emit(Instruction::GetAttr(fname.clone()));
                        self.emit_store_temp(&field_temp);
                        self.gen_match_pattern_test(&field_temp, other, &[], fail_label)?;
                    }
                }
            }
        } else {
            for (i, arg) in args.iter().enumerate() {
                match arg {
                    Pattern::Bind(_) => {}
                    other => {
                        let field_temp =
                            Self::match_binding_temp(temp, path, &format!("__slot_{i}"));
                        self.emit_load_match_slot(temp, path, i)?;
                        self.emit_store_temp(&field_temp);
                        self.gen_match_pattern_test(&field_temp, other, &[], fail_label)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn emit_load_match_slot(&mut self, temp: &str, path: &[usize], index: usize) -> Result<()> {
        self.emit_load_match_at(temp, path);
        self.codegen.emit(Instruction::PushSmall(index as i64));
        self.codegen
            .emit(Instruction::Load("__struct_slot__".into()));
        self.codegen.emit(Instruction::Call { argc: 2 });
        Ok(())
    }

    fn gen_match_pattern_elem_test(
        &mut self,
        temp: &str,
        elem: &PatternElem,
        path: &[usize],
        fail_label: usize,
    ) -> Result<()> {
        match elem {
            PatternElem::Bind(_) => Ok(()),
            PatternElem::Nested(pat) => self.gen_match_pattern_test(temp, pat, path, fail_label),
            PatternElem::Value(expr) => {
                self.emit_load_match_at(temp, path);
                self.gen_expr(expr)?;
                self.codegen.emit(Instruction::MatchEq);
                self.codegen.emit(Instruction::GotoIfNot(fail_label));
                Ok(())
            }
        }
    }

    fn gen_match_pattern_bindings(
        &mut self,
        temp: &str,
        pattern: &Pattern,
        path: &[usize],
    ) -> Result<()> {
        match pattern {
            Pattern::Destruct(pattern) => {
                for name in pattern.bound_names() {
                    self.emit_load_temp(&Self::match_binding_temp(temp, path, &name));
                    self.emit_bind_name(&name);
                }
            }
            Pattern::Bind(name) => {
                self.emit_load_match_at(temp, path);
                self.emit_bind_name(name);
            }
            Pattern::List(elems) | Pattern::Tuple(elems) => {
                for (i, elem) in elems.iter().enumerate() {
                    let mut child_path = path.to_vec();
                    child_path.push(i);
                    self.gen_match_pattern_elem_bindings(temp, elem, &child_path)?;
                }
            }
            Pattern::Struct { fields, .. } => {
                for field in fields {
                    self.emit_load_match_at(temp, path);
                    self.codegen.emit(Instruction::GetAttr(field.clone()));
                    self.emit_bind_name(field);
                }
            }
            Pattern::Or(_alts) => {
                return Err(RuntimeError::msg("or pattern in bindings"));
            }
            Pattern::Call { type_name, args } => {
                if self.program.variant_defs.contains_key(type_name) {
                    if let Some(inner) = args.first() {
                        let payload_temp = Self::match_binding_temp(temp, path, "__payload");
                        self.emit_load_match_at(temp, path);
                        self.codegen
                            .emit(Instruction::Load("__variant_payload__".into()));
                        self.codegen.emit(Instruction::Call { argc: 1 });
                        self.emit_store_temp(&payload_temp);
                        self.gen_match_pattern_bindings(&payload_temp, inner, &[])?;
                    }
                } else if let Some(sdef) = self
                    .program
                    .struct_defs
                    .get(&self.resolve_match_type_name(type_name))
                    .cloned()
                {
                    let field_names = sdef.fields.clone();
                    if args.len() != field_names.len() {
                        return Err(RuntimeError::value_err("case pattern arity mismatch"));
                    }
                    for (i, arg) in args.iter().enumerate() {
                        let fname = &field_names[i];
                        match arg {
                            Pattern::Bind(bind_name) => {
                                self.emit_load_match_at(temp, path);
                                self.codegen.emit(Instruction::GetAttr(fname.clone()));
                                self.emit_bind_name(bind_name);
                            }
                            other => {
                                let field_temp =
                                    Self::match_binding_temp(temp, path, &format!("__field_{i}"));
                                self.emit_load_match_at(temp, path);
                                self.codegen.emit(Instruction::GetAttr(fname.clone()));
                                self.emit_store_temp(&field_temp);
                                self.gen_match_pattern_bindings(&field_temp, other, &[])?;
                            }
                        }
                    }
                } else {
                    for (i, arg) in args.iter().enumerate() {
                        let field_temp =
                            Self::match_binding_temp(temp, path, &format!("__slot_{i}"));
                        self.emit_load_match_slot(temp, path, i)?;
                        self.emit_store_temp(&field_temp);
                        match arg {
                            Pattern::Bind(bind_name) => {
                                self.emit_load_temp(&field_temp);
                                self.emit_bind_name(bind_name);
                            }
                            other => {
                                self.gen_match_pattern_bindings(&field_temp, other, &[])?;
                            }
                        }
                    }
                }
            }
            Pattern::Value(_) => {}
        }
        Ok(())
    }

    fn gen_match_pattern_elem_bindings(
        &mut self,
        temp: &str,
        elem: &PatternElem,
        path: &[usize],
    ) -> Result<()> {
        match elem {
            PatternElem::Bind(name) => {
                self.emit_load_match_at(temp, path);
                self.emit_bind_name(name);
                Ok(())
            }
            PatternElem::Nested(pat) => self.gen_match_pattern_bindings(temp, pat, path),
            PatternElem::Value(_) => Ok(()),
        }
    }

    fn emit_load_match_at(&mut self, temp: &str, path: &[usize]) {
        self.emit_load_temp(temp);
        for &idx in path {
            self.codegen.emit(Instruction::PushSmall(idx as i64));
            self.codegen.emit(Instruction::Index);
        }
    }

    /// 栈顶为待解构值；绑定后栈净弹出该值。
    pub(super) fn gen_destruct_bind(
        &mut self,
        pattern: &DestructPattern,
        is_const: bool,
        declaring: bool,
    ) -> Result<()> {
        match pattern {
            DestructPattern::Name(name) => {
                if declaring {
                    self.emit_bind_name_flags(name, is_const);
                } else {
                    self.emit_store_name(name);
                }
            }
            DestructPattern::Discard => {
                self.codegen.emit(Instruction::Pop);
            }
            DestructPattern::Tuple(elems) | DestructPattern::List(elems) => {
                let (before, rest, after) = split_destruct_elems(elems)?;
                if let Some(rest_elem) = rest {
                    self.codegen.emit(Instruction::UnpackRest {
                        before: before.len(),
                        after: after.len(),
                    });
                    for pat in after.iter().rev() {
                        self.gen_destruct_bind(pat, is_const, declaring)?;
                    }
                    match rest_elem {
                        DestructElem::Rest(name) => {
                            if declaring {
                                self.emit_bind_name_flags(name, is_const);
                            } else {
                                self.emit_store_name(name);
                            }
                        }
                        DestructElem::RestDiscard => {
                            self.codegen.emit(Instruction::Pop);
                        }
                        DestructElem::Pat(_) => {
                            return Err(RuntimeError::msg("internal: rest slot is not Rest"));
                        }
                    }
                    for pat in before.iter().rev() {
                        self.gen_destruct_bind(pat, is_const, declaring)?;
                    }
                } else {
                    let n = before.len();
                    self.codegen.emit(Instruction::UnpackExact(n));
                    for pat in before.iter().rev() {
                        self.gen_destruct_bind(pat, is_const, declaring)?;
                    }
                }
            }
            DestructPattern::Dict { entries, rest } => {
                // Convert the source to a dictionary once. This is important for
                // user-defined __unpack__: it is an observable call and must not
                // run once per extracted key.
                self.codegen
                    .emit(Instruction::Load("__unpack_view__".into()));
                self.codegen.emit(Instruction::Call { argc: 1 });
                let view = self.codegen.fresh_temp("__unpack_view");
                self.emit_store_temp(&view);

                for entry in entries {
                    self.emit_load_temp(&view);
                    self.codegen
                        .emit(Instruction::Push(Value::Text(entry.key.clone())));
                    if let Some(default) = &entry.default {
                        self.codegen
                            .emit(Instruction::Load("__unpack_optional__".into()));
                        self.codegen.emit(Instruction::Call { argc: 2 });
                        let option = self.codegen.fresh_temp("__unpack_option");
                        self.emit_store_temp(&option);
                        let use_default = self.codegen.fresh_label();
                        let have_value = self.codegen.fresh_label();
                        self.emit_load_temp(&option);
                        self.codegen.emit(Instruction::PushSmall(0));
                        self.codegen.emit(Instruction::Index);
                        self.codegen.emit(Instruction::GotoIfNot(use_default));
                        self.emit_load_temp(&option);
                        self.codegen.emit(Instruction::PushSmall(1));
                        self.codegen.emit(Instruction::Index);
                        self.codegen.emit(Instruction::Goto(have_value));
                        self.codegen.mark_label(use_default);
                        self.gen_expr(default)?;
                        self.codegen.mark_label(have_value);
                    } else {
                        self.codegen
                            .emit(Instruction::Load("__unpack_required__".into()));
                        self.codegen.emit(Instruction::Call { argc: 2 });
                    }
                    if declaring {
                        self.emit_bind_name_flags(&entry.binding, is_const);
                    } else {
                        self.emit_store_name(&entry.binding);
                    }
                }

                if let Some(rest) = rest {
                    self.emit_load_temp(&view);
                    for entry in entries {
                        self.codegen
                            .emit(Instruction::Push(Value::Text(entry.key.clone())));
                    }
                    self.codegen.emit(Instruction::VecNew(entries.len()));
                    self.codegen
                        .emit(Instruction::Load("__unpack_rest__".into()));
                    self.codegen.emit(Instruction::Call { argc: 2 });
                    if declaring {
                        self.emit_bind_name_flags(rest, is_const);
                    } else {
                        self.emit_store_name(rest);
                    }
                }
            }
        }
        Ok(())
    }
}
