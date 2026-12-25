//! 额外静态检查：重复声明/参数、硬类型赋值与返回、常量失败、`go` 共享赋值等。

use std::collections::HashSet;

use crate::ast::{Block, Expr, ExprKind, LValue, LocatedStmt, Stmt, Visibility};

use super::Diagnostic;
use super::control_flow::check_control_flow;
use super::immutable::{destruct_binding_names, visit_destruct_defaults};
use super::type_names::{literal_type_name, type_ann_name, types_compatible};
use super::unreachable::stmt_definitely_exits;
use super::unused::walk_block_uses;

pub(super) fn collect_type_names(stmts: &Block) -> HashSet<String> {
    let mut names = HashSet::new();
    for n in crate::type_registry::global_type_names() {
        names.insert(n.to_string());
    }
    for st in stmts {
        match &st.stmt {
            Stmt::StructDecl { name, .. }
            | Stmt::EnumDecl { name, .. }
            | Stmt::VariantDecl { name, .. }
            | Stmt::ProtocolDecl { name, .. } => {
                names.insert(name.clone());
            }
            _ => {}
        }
    }
    names
}

pub(super) fn walk_block_extra(
    stmts: &Block,
    outer: &HashSet<String>,
    types: &HashSet<String>,
    diags: &mut Vec<Diagnostic>,
) {
    check_duplicate_block_bindings(stmts, diags);
    let mut scope = outer.clone();
    for st in stmts {
        bind_stmt_names(&st.stmt, &mut scope);
    }
    for st in stmts {
        walk_stmt_extra(st, &scope, types, diags);
    }
}

fn check_duplicate_block_bindings(stmts: &Block, diags: &mut Vec<Diagnostic>) {
    let mut seen = HashSet::new();
    // Names currently bound by a `use`/`import`. Re-exporting the same name from
    // another import is allowed (the later import wins, matching VM binding),
    // while any other duplicate declaration is still reported as before.
    let mut import_bound = HashSet::new();
    for located in stmts {
        let is_import = matches!(&located.stmt, Stmt::Use { .. } | Stmt::Import { .. });
        for name in statement_binding_names(&located.stmt) {
            let duplicate = if is_import {
                seen.contains(&name) && !import_bound.contains(&name)
            } else {
                seen.contains(&name)
            };
            if !is_import {
                // A non-import declaration takes ownership of the name again.
                import_bound.remove(&name);
            }
            if duplicate {
                diags.push((
                    located.line,
                    located.column,
                    format!("duplicate binding `{name}` in the same scope"),
                ));
            } else {
                seen.insert(name.clone());
                if is_import {
                    import_bound.insert(name);
                }
            }
        }
    }
}

fn statement_binding_names(stmt: &Stmt) -> Vec<String> {
    match stmt {
        Stmt::VarDecl { name, .. }
        | Stmt::FuncDecl { name, .. }
        | Stmt::FriendFuncDecl { name, .. }
        | Stmt::StructDecl { name, .. }
        | Stmt::EnumDecl { name, .. }
        | Stmt::VariantDecl { name, .. }
        | Stmt::ProtocolDecl { name, .. }
        | Stmt::MacroDecl { name, .. } => vec![name.clone()],
        Stmt::DestructDecl { pattern, .. } => destruct_binding_names(pattern),
        Stmt::Import { path, alias, .. } => {
            let local = alias.as_deref().unwrap_or(path);
            vec![crate::paths::last_segment(local).to_string()]
        }
        Stmt::Use { items, .. } => items
            .iter()
            .map(|item| item.alias.as_deref().unwrap_or(&item.name).to_string())
            .collect(),
        _ => Vec::new(),
    }
}

fn bind_stmt_names(stmt: &Stmt, scope: &mut HashSet<String>) {
    match stmt {
        Stmt::VarDecl { name, .. } => {
            scope.insert(name.clone());
        }
        Stmt::FuncDecl { name, .. }
        | Stmt::FriendFuncDecl { name, .. }
        | Stmt::StructDecl { name, .. }
        | Stmt::EnumDecl { name, .. }
        | Stmt::VariantDecl { name, .. }
        | Stmt::ProtocolDecl { name, .. }
        | Stmt::MacroDecl { name, .. } => {
            scope.insert(name.clone());
        }
        Stmt::Import { path, alias, .. } => {
            let key = alias.as_deref().unwrap_or(path.as_str());
            scope.insert(crate::paths::last_segment(key).to_string());
        }
        Stmt::Use { items, .. } => {
            for it in items {
                scope.insert(it.alias.as_deref().unwrap_or(&it.name).to_string());
            }
        }
        _ => {}
    }
}

fn walk_stmt_extra(
    st: &LocatedStmt,
    scope: &HashSet<String>,
    types: &HashSet<String>,
    diags: &mut Vec<Diagnostic>,
) {
    match &st.stmt {
        Stmt::VarDecl {
            type_expr,
            type_strong,
            init,
            ..
        } => {
            if *type_strong && let (Some(ty), Some(init)) = (type_expr, init) {
                check_hard_assign(ty, init, diags);
            }
            if let Some(init) = init {
                walk_expr_extra(init, scope, types, diags);
            }
            if let Some(type_expr) = type_expr {
                walk_expr_extra(type_expr, scope, types, diags);
            }
        }
        Stmt::DestructDecl { pattern, init, .. }
        | Stmt::DestructAssign {
            pattern,
            value: init,
        } => {
            walk_expr_extra(init, scope, types, diags);
            visit_destruct_defaults(pattern, &mut |expr| {
                walk_expr_extra(expr, scope, types, diags);
            });
        }
        Stmt::Assign { target, value } => {
            walk_lvalue_extra(target, scope, types, diags);
            walk_expr_extra(value, scope, types, diags);
        }
        Stmt::FuncDecl {
            decorators,
            params,
            body,
            return_type,
            return_wrapper,
            return_strong,
            type_params,
            ..
        } => {
            check_parameter_list(params, st.line, st.column, diags);
            check_type_params(type_params, types, st.line, st.column, diags);
            let mut inner = scope.clone();
            for p in params {
                inner.extend(p.bound_names());
                if let Some(type_expr) = &p.type_expr {
                    walk_expr_extra(type_expr, scope, types, diags);
                }
                if let Some(default) = &p.default_expr {
                    walk_expr_extra(default, scope, types, diags);
                }
            }
            for decorator in decorators {
                walk_expr_extra(decorator, scope, types, diags);
            }
            if let Some(return_type) = return_type {
                walk_expr_extra(return_type, scope, types, diags);
            }
            if let Some(return_wrapper) = return_wrapper {
                walk_expr_extra(return_wrapper, scope, types, diags);
            }
            unused_in_function(params, body, diags);
            if *return_strong && let Some(rt) = return_type {
                check_hard_returns(rt, body, st.line, st.column, diags);
            }
            walk_block_extra(body, &inner, types, diags);
        }
        Stmt::FriendFuncDecl {
            params: Some(params),
            body,
            return_type,
            return_strong,
            return_wrapper,
            ..
        } => {
            check_parameter_list(params, st.line, st.column, diags);
            for param in params {
                if let Some(type_expr) = &param.type_expr {
                    walk_expr_extra(type_expr, scope, types, diags);
                }
                if let Some(default) = &param.default_expr {
                    walk_expr_extra(default, scope, types, diags);
                }
            }
            if let Some(return_type) = return_type {
                walk_expr_extra(return_type, scope, types, diags);
            }
            if let Some(return_wrapper) = return_wrapper {
                walk_expr_extra(return_wrapper, scope, types, diags);
            }
            if let Some(body) = body {
                if *return_strong && let Some(return_type) = return_type {
                    check_hard_returns(return_type, body, st.line, st.column, diags);
                }
                let mut inner = scope.clone();
                for param in params {
                    inner.extend(param.bound_names());
                }
                unused_in_function(params, body, diags);
                walk_block_extra(body, &inner, types, diags);
            }
        }
        Stmt::Return(Some(e)) | Stmt::Yield(Some(e)) => {
            walk_expr_extra(e, scope, types, diags);
        }
        Stmt::YieldFrom(e) | Stmt::Throw(e) | Stmt::Expr(e) => {
            walk_expr_extra(e, scope, types, diags);
        }
        Stmt::If {
            cond,
            then_block,
            elifs,
            else_block,
        } => {
            walk_expr_extra(cond, scope, types, diags);
            walk_block_extra(then_block, scope, types, diags);
            for (c, b) in elifs {
                walk_expr_extra(c, scope, types, diags);
                walk_block_extra(b, scope, types, diags);
            }
            if let Some(b) = else_block {
                walk_block_extra(b, scope, types, diags);
            }
        }
        Stmt::While { cond, body, .. } => {
            walk_expr_extra(cond, scope, types, diags);
            walk_block_extra(body, scope, types, diags);
        }
        Stmt::Loop { count, body, .. } => {
            if let Some(c) = count {
                walk_expr_extra(c, scope, types, diags);
            }
            walk_block_extra(body, scope, types, diags);
        }
        Stmt::For {
            items,
            body,
            else_block,
            ..
        } => {
            let mut inner = scope.clone();
            for item in items {
                walk_expr_extra(&item.iterable, scope, types, diags);
                inner.extend(item.bound_names());
            }
            walk_block_extra(body, &inner, types, diags);
            if let Some(else_block) = else_block {
                walk_block_extra(else_block, scope, types, diags);
            }
        }
        Stmt::Defer(body) => walk_block_extra(body, scope, types, diags),
        Stmt::Try {
            body,
            catches,
            else_block,
        } => {
            walk_block_extra(body, scope, types, diags);
            for c in catches {
                let mut inner = scope.clone();
                if let crate::ast::CatchPattern::Bind { name, .. } = &c.pattern {
                    inner.insert(name.clone());
                }
                walk_block_extra(&c.body, &inner, types, diags);
            }
            if let Some(b) = else_block {
                walk_block_extra(b, scope, types, diags);
            }
        }
        Stmt::Match {
            subject,
            cases,
            else_block,
        } => {
            walk_expr_extra(subject, scope, types, diags);
            for c in cases {
                walk_pattern_extra(&c.pattern, scope, types, diags);
                let mut inner = scope.clone();
                for name in pattern_binding_names(&c.pattern) {
                    inner.insert(name);
                }
                walk_block_extra(&c.body, &inner, types, diags);
            }
            if let Some(b) = else_block {
                walk_block_extra(b, scope, types, diags);
            }
        }
        Stmt::With { context, body, .. } => {
            walk_expr_extra(context, scope, types, diags);
            let mut inner = scope.clone();
            if let Stmt::With {
                alias: Some(pattern),
                ..
            } = &st.stmt
            {
                inner.extend(destruct_binding_names(pattern));
            }
            walk_block_extra(body, &inner, types, diags);
        }
        Stmt::Block(b) => walk_block_extra(b, scope, types, diags),
        Stmt::StructDecl {
            type_params,
            fields,
            methods,
            layout,
            ..
        } => {
            check_type_params(type_params, types, st.line, st.column, diags);
            check_duplicate_names(
                "struct field",
                fields.iter().map(|field| field.name.as_str()),
                st.line,
                st.column,
                diags,
            );
            // Repeated overload methods intentionally form a dispatch set.
            // Only ordinary methods overwrite one another silently.
            check_duplicate_names(
                "struct method",
                methods
                    .iter()
                    .filter(|method| !method.overload)
                    .map(|method| method.name.as_str()),
                st.line,
                st.column,
                diags,
            );
            for (_, bound) in type_params {
                if let Some(bound) = bound {
                    walk_expr_extra(bound, scope, types, diags);
                }
            }
            if let Some(layout) = layout {
                walk_expr_extra(layout, scope, types, diags);
            }
            for field in fields {
                if let Some(type_expr) = &field.type_expr {
                    walk_expr_extra(type_expr, scope, types, diags);
                }
                if let Some(default) = &field.default_expr {
                    if field.type_strong
                        && let Some(type_expr) = &field.type_expr
                    {
                        check_hard_assign(type_expr, default, diags);
                    }
                    walk_expr_extra(default, scope, types, diags);
                }
            }
            for m in methods {
                check_parameter_list(&m.params, st.line, st.column, diags);
                let mut inner = scope.clone();
                inner.insert("self".into());
                for param in &m.params {
                    inner.extend(param.bound_names());
                    if let Some(type_expr) = &param.type_expr {
                        walk_expr_extra(type_expr, scope, types, diags);
                    }
                    if let Some(default) = &param.default_expr {
                        walk_expr_extra(default, scope, types, diags);
                    }
                }
                if let Some(return_type) = &m.return_type {
                    walk_expr_extra(return_type, scope, types, diags);
                }
                if let Some(return_wrapper) = &m.return_wrapper {
                    walk_expr_extra(return_wrapper, scope, types, diags);
                }
                if m.return_strong
                    && let Some(return_type) = &m.return_type
                {
                    check_hard_returns(return_type, &m.body, st.line, st.column, diags);
                }
                walk_block_extra(&m.body, &inner, types, diags);
            }
        }
        Stmt::EnumDecl {
            members, methods, ..
        } => {
            check_duplicate_names(
                "enum member",
                members
                    .iter()
                    .map(|member| member.name.as_str())
                    .chain(methods.iter().map(|method| method.name.as_str())),
                st.line,
                st.column,
                diags,
            );
            for member in members {
                if let Some(value) = &member.value {
                    walk_expr_extra(value, scope, types, diags);
                }
            }
            for method in methods {
                check_parameter_list(&method.params, st.line, st.column, diags);
                let mut inner = scope.clone();
                inner.insert("self".into());
                for param in &method.params {
                    inner.extend(param.bound_names());
                    if let Some(type_expr) = &param.type_expr {
                        walk_expr_extra(type_expr, scope, types, diags);
                    }
                    if let Some(default) = &param.default_expr {
                        walk_expr_extra(default, scope, types, diags);
                    }
                }
                walk_block_extra(&method.body, &inner, types, diags);
            }
        }
        Stmt::VariantDecl {
            type_params, cases, ..
        } => {
            check_type_params(type_params, types, st.line, st.column, diags);
            check_duplicate_names(
                "variant case",
                cases.iter().map(|case| case.name.as_str()),
                st.line,
                st.column,
                diags,
            );
            for case in cases {
                check_duplicate_names(
                    "variant field",
                    case.fields.iter().map(|field| field.name.as_str()),
                    st.line,
                    st.column,
                    diags,
                );
                for field in &case.fields {
                    if let Some(type_expr) = &field.type_expr {
                        walk_expr_extra(type_expr, scope, types, diags);
                    }
                    if let Some(default) = &field.default_expr {
                        walk_expr_extra(default, scope, types, diags);
                    }
                }
            }
        }
        Stmt::MacroDecl {
            param_name, body, ..
        } => {
            let mut inner = scope.clone();
            if !param_name.is_empty() {
                inner.insert(param_name.clone());
            }
            walk_block_extra(body, &inner, types, diags);
        }
        Stmt::ProtocolDecl { members, .. } => {
            check_duplicate_names(
                "protocol member",
                members.iter().map(|member| match member {
                    crate::ast::ProtocolMember::Method { name, .. }
                    | crate::ast::ProtocolMember::Field { name, .. } => name.as_str(),
                }),
                st.line,
                st.column,
                diags,
            );
            for member in members {
                if let crate::ast::ProtocolMember::Method { params, .. } = member {
                    check_parameter_list(params, st.line, st.column, diags);
                }
            }
        }
        Stmt::Del(target) => walk_del_target_extra(target, scope, types, diags),
        _ => {}
    }
}

fn check_duplicate_names<'a>(
    kind: &str,
    names: impl IntoIterator<Item = &'a str>,
    line: usize,
    column: usize,
    diags: &mut Vec<Diagnostic>,
) {
    let mut seen = HashSet::new();
    for name in names {
        if !seen.insert(name) {
            diags.push((line, column, format!("duplicate {kind} `{name}`")));
        }
    }
}

fn walk_lvalue_extra(
    target: &LValue,
    scope: &HashSet<String>,
    types: &HashSet<String>,
    diags: &mut Vec<Diagnostic>,
) {
    match target {
        LValue::Name(_) => {}
        LValue::Member { object, .. } => walk_expr_extra(object, scope, types, diags),
        LValue::Index { object, index } => {
            walk_expr_extra(object, scope, types, diags);
            walk_expr_extra(index, scope, types, diags);
        }
        LValue::Slice {
            object,
            start,
            end,
            step,
        } => {
            walk_expr_extra(object, scope, types, diags);
            for part in [start, end, step].into_iter().flatten() {
                walk_expr_extra(part, scope, types, diags);
            }
        }
    }
}

fn walk_del_target_extra(
    target: &crate::ast::DelTarget,
    scope: &HashSet<String>,
    types: &HashSet<String>,
    diags: &mut Vec<Diagnostic>,
) {
    match target {
        crate::ast::DelTarget::Name(_) => {}
        crate::ast::DelTarget::Member { object, .. } => {
            walk_expr_extra(object, scope, types, diags);
        }
        crate::ast::DelTarget::Index { object, index } => {
            walk_expr_extra(object, scope, types, diags);
            walk_expr_extra(index, scope, types, diags);
        }
    }
}

fn walk_pattern_extra(
    pattern: &crate::ast::Pattern,
    scope: &HashSet<String>,
    types: &HashSet<String>,
    diags: &mut Vec<Diagnostic>,
) {
    use crate::ast::{Pattern, PatternElem};
    match pattern {
        Pattern::Destruct(pattern) => visit_destruct_defaults(pattern, &mut |expr| {
            walk_expr_extra(expr, scope, types, diags)
        }),
        Pattern::Value(value) => walk_expr_extra(value, scope, types, diags),
        Pattern::List(items) | Pattern::Tuple(items) => {
            for item in items {
                match item {
                    PatternElem::Nested(pattern) => {
                        walk_pattern_extra(pattern, scope, types, diags);
                    }
                    PatternElem::Value(value) => walk_expr_extra(value, scope, types, diags),
                    PatternElem::Bind(_) => {}
                }
            }
        }
        Pattern::Or(patterns) => {
            for pattern in patterns {
                walk_pattern_extra(pattern, scope, types, diags);
            }
        }
        Pattern::Call { args, .. } => {
            for pattern in args {
                walk_pattern_extra(pattern, scope, types, diags);
            }
        }
        Pattern::Bind(_) | Pattern::Struct { .. } => {}
    }
}

fn pattern_binding_names(pattern: &crate::ast::Pattern) -> Vec<String> {
    use crate::ast::{Pattern, PatternElem};
    match pattern {
        Pattern::Destruct(pattern) => pattern.bound_names(),
        Pattern::Bind(name) => vec![name.clone()],
        Pattern::List(items) | Pattern::Tuple(items) => items
            .iter()
            .flat_map(|item| match item {
                PatternElem::Bind(name) => vec![name.clone()],
                PatternElem::Nested(pattern) => pattern_binding_names(pattern),
                PatternElem::Value(_) => Vec::new(),
            })
            .collect(),
        Pattern::Struct { fields, .. } => fields.clone(),
        Pattern::Or(patterns) => patterns
            .first()
            .map(pattern_binding_names)
            .unwrap_or_default(),
        Pattern::Call { args, .. } => args.iter().flat_map(pattern_binding_names).collect(),
        Pattern::Value(_) => Vec::new(),
    }
}

fn check_type_params(
    type_params: &[(String, Option<Expr>)],
    types: &HashSet<String>,
    line: usize,
    col: usize,
    diags: &mut Vec<Diagnostic>,
) {
    check_duplicate_names(
        "type parameter",
        type_params.iter().map(|(name, _)| name.as_str()),
        line,
        col,
        diags,
    );
    for (name, bound) in type_params {
        let Some(bound) = bound else { continue };
        let Some(tn) = type_ann_name(bound) else {
            continue;
        };
        if !types.contains(&tn) {
            diags.push((
                bound.loc.line.max(line),
                bound.loc.column.max(col),
                format!("unknown protocol or type bound `{tn}` on `{name}`"),
            ));
        }
    }
}

fn check_parameter_list(
    params: &[crate::ast::FuncParam],
    line: usize,
    column: usize,
    diags: &mut Vec<Diagnostic>,
) {
    let mut names = HashSet::new();
    let mut variadic = 0usize;
    let mut kw_variadic = 0usize;
    for param in params {
        for name in param.bound_names() {
            if !names.insert(name.clone()) {
                diags.push((line, column, format!("duplicate parameter `{name}`")));
            }
        }
        variadic += usize::from(param.is_variadic);
        kw_variadic += usize::from(param.is_kwvariadic);
        if param.type_strong
            && let (Some(type_expr), Some(default)) = (&param.type_expr, &param.default_expr)
        {
            let expected = type_ann_name(type_expr);
            let actual = literal_type_name(default);
            if let (Some(expected), Some(actual)) = (expected, actual)
                && !types_compatible(&expected, actual)
            {
                diags.push((
                            default.loc.line,
                            default.loc.column,
                            format!(
                                "default value for parameter `{}` has type {actual}; hard parameter requires {expected}",
                                param.name
                            ),
                        ));
            }
        }
    }
    if variadic > 1 {
        diags.push((
            line,
            column,
            "a function can have at most one variadic parameter".into(),
        ));
    }
    if kw_variadic > 1 {
        diags.push((
            line,
            column,
            "a function can have at most one keyword-variadic parameter".into(),
        ));
    }
}

fn unused_in_function(params: &[crate::ast::FuncParam], body: &Block, diags: &mut Vec<Diagnostic>) {
    let mut used = HashSet::new();
    walk_block_uses(body, &mut used);
    for p in params {
        if p.name.starts_with('_') || p.name == "self" {
            continue;
        }
        if !used.contains(&p.name) {
            diags.push((
                body.first().map(|s| s.line).unwrap_or(1),
                1,
                format!("unused variable `{0}`", p.name),
            ));
        }
    }
    let mut locals: Vec<(String, usize, usize, bool)> = Vec::new();
    collect_local_lets(body, &mut locals);
    for (name, line, col, exported) in locals {
        if exported || name.starts_with('_') {
            continue;
        }
        if !used.contains(&name) {
            diags.push((line, col, format!("unused variable `{name}`")));
        }
    }
}

fn collect_local_lets(body: &Block, out: &mut Vec<(String, usize, usize, bool)>) {
    for st in body {
        if let Stmt::VarDecl {
            name, visibility, ..
        } = &st.stmt
        {
            out.push((
                name.clone(),
                st.line,
                st.column,
                matches!(visibility, Visibility::Exported),
            ));
        }
        match &st.stmt {
            Stmt::If {
                then_block,
                elifs,
                else_block,
                ..
            } => {
                collect_local_lets(then_block, out);
                for (_, branch) in elifs {
                    collect_local_lets(branch, out);
                }
                if let Some(branch) = else_block {
                    collect_local_lets(branch, out);
                }
            }
            Stmt::While { body, .. }
            | Stmt::Loop { body, .. }
            | Stmt::With { body, .. }
            | Stmt::Block(body)
            | Stmt::Defer(body) => collect_local_lets(body, out),
            Stmt::For {
                body, else_block, ..
            } => {
                collect_local_lets(body, out);
                if let Some(else_block) = else_block {
                    collect_local_lets(else_block, out);
                }
            }
            Stmt::Try {
                body,
                catches,
                else_block,
            } => {
                collect_local_lets(body, out);
                for catch in catches {
                    collect_local_lets(&catch.body, out);
                }
                if let Some(branch) = else_block {
                    collect_local_lets(branch, out);
                }
            }
            Stmt::Match {
                cases, else_block, ..
            } => {
                for case in cases {
                    collect_local_lets(&case.body, out);
                }
                if let Some(branch) = else_block {
                    collect_local_lets(branch, out);
                }
            }
            _ => {}
        }
    }
}

fn check_hard_assign(ty: &Expr, init: &Expr, diags: &mut Vec<Diagnostic>) {
    let Some(ann) = type_ann_name(ty) else { return };
    let Some(lit) = literal_type_name(init) else {
        return;
    };
    if !types_compatible(&ann, lit) {
        diags.push((
            init.loc.line,
            init.loc.column,
            format!("cannot assign `{lit}` to hard type `{ann}`"),
        ));
    }
}

fn check_hard_returns(
    ty: &Expr,
    body: &Block,
    declaration_line: usize,
    declaration_column: usize,
    diags: &mut Vec<Diagnostic>,
) {
    let Some(ann) = type_ann_name(ty) else { return };
    check_hard_returns_in_block(&ann, body, diags);
    let tail = body
        .iter()
        .rev()
        .find(|located| !matches!(located.stmt, Stmt::Comment { .. }));
    if let Some(LocatedStmt {
        stmt: Stmt::Expr(expr),
        ..
    }) = tail
    {
        if let Some(actual) = literal_type_name(expr)
            && !types_compatible(&ann, actual)
        {
            diags.push((
                expr.loc.line,
                expr.loc.column,
                format!("cannot return {actual} from hard type {ann}"),
            ));
        }
        return;
    }
    if !types_compatible(&ann, "nonetype")
        && !tail.is_some_and(|located| stmt_definitely_exits(&located.stmt))
    {
        diags.push((
            declaration_line,
            declaration_column,
            format!("not all paths return a value for hard return type {ann}"),
        ));
    }
}

fn check_hard_returns_in_block(ann: &str, body: &Block, diags: &mut Vec<Diagnostic>) {
    for st in body {
        match &st.stmt {
            Stmt::Return(Some(expr)) => {
                if let Some(actual) = literal_type_name(expr)
                    && !types_compatible(ann, actual)
                {
                    diags.push((
                        expr.loc.line,
                        expr.loc.column,
                        format!("cannot return {actual} from hard type {ann}"),
                    ));
                }
            }
            Stmt::Return(None) if !types_compatible(ann, "nonetype") => diags.push((
                st.line,
                st.column,
                format!("bare return is incompatible with hard type {ann}"),
            )),
            Stmt::If {
                then_block,
                elifs,
                else_block,
                ..
            } => {
                check_hard_returns_in_block(ann, then_block, diags);
                for (_, branch) in elifs {
                    check_hard_returns_in_block(ann, branch, diags);
                }
                if let Some(branch) = else_block {
                    check_hard_returns_in_block(ann, branch, diags);
                }
            }
            Stmt::While { body, .. }
            | Stmt::Loop { body, .. }
            | Stmt::With { body, .. }
            | Stmt::Block(body)
            | Stmt::Defer(body) => check_hard_returns_in_block(ann, body, diags),
            Stmt::For {
                body, else_block, ..
            } => {
                check_hard_returns_in_block(ann, body, diags);
                if let Some(else_block) = else_block {
                    check_hard_returns_in_block(ann, else_block, diags);
                }
            }
            Stmt::Try {
                body,
                catches,
                else_block,
            } => {
                check_hard_returns_in_block(ann, body, diags);
                for catch in catches {
                    check_hard_returns_in_block(ann, &catch.body, diags);
                }
                if let Some(branch) = else_block {
                    check_hard_returns_in_block(ann, branch, diags);
                }
            }
            Stmt::Match {
                cases, else_block, ..
            } => {
                for case in cases {
                    check_hard_returns_in_block(ann, &case.body, diags);
                }
                if let Some(branch) = else_block {
                    check_hard_returns_in_block(ann, branch, diags);
                }
            }
            Stmt::FuncDecl { .. }
            | Stmt::FriendFuncDecl { .. }
            | Stmt::MacroDecl { .. }
            | Stmt::StructDecl { .. }
            | Stmt::EnumDecl { .. } => {}
            _ => {}
        }
    }
}

fn walk_expr_extra(
    expr: &Expr,
    scope: &HashSet<String>,
    types: &HashSet<String>,
    diags: &mut Vec<Diagnostic>,
) {
    check_constant_failure(expr, diags);
    if let ExprKind::Go { operand } = &expr.kind {
        check_go_shared(operand, scope, diags);
        walk_expr_extra(operand, scope, types, diags);
        return;
    }
    match &expr.kind {
        ExprKind::DoFunc {
            body,
            params,
            return_type,
            return_strong,
            return_wrapper,
            ..
        } => {
            // A `do` expression is a function boundary just like `func`: loop
            // labels from the surrounding expression cannot be targeted from
            // its body, while return/yield are valid inside it.
            check_control_flow(body, 1, &[], false, diags);
            check_parameter_list(params, expr.loc.line, expr.loc.column, diags);
            let mut inner = scope.clone();
            for p in params {
                inner.extend(p.bound_names());
                if let Some(type_expr) = &p.type_expr {
                    walk_expr_extra(type_expr, scope, types, diags);
                }
                if let Some(default) = &p.default_expr {
                    walk_expr_extra(default, scope, types, diags);
                }
            }
            if let Some(return_type) = return_type {
                walk_expr_extra(return_type, scope, types, diags);
            }
            if let Some(return_wrapper) = return_wrapper {
                walk_expr_extra(return_wrapper, scope, types, diags);
            }
            if *return_strong && let Some(return_type) = return_type {
                check_hard_returns(return_type, body, expr.loc.line, expr.loc.column, diags);
            }
            walk_block_extra(body, &inner, types, diags);
        }
        ExprKind::Unary { operand, .. }
        | ExprKind::Handle { operand }
        | ExprKind::Snap { operand }
        | ExprKind::TryPropagate { operand }
        | ExprKind::Await { operand } => walk_expr_extra(operand, scope, types, diags),
        ExprKind::Binary { left, right, .. } | ExprKind::Pipeline { left, right, .. } => {
            walk_expr_extra(left, scope, types, diags);
            walk_expr_extra(right, scope, types, diags);
        }
        ExprKind::Call { callee, args } => {
            let mut named = HashSet::new();
            let mut saw_named = false;
            for arg in args {
                if let Some(name) = &arg.name {
                    saw_named = true;
                    if !named.insert(name) {
                        diags.push((
                            arg.value.loc.line,
                            arg.value.loc.column,
                            format!("duplicate named argument `{name}`"),
                        ));
                    }
                } else if saw_named && !arg.is_splat && !arg.is_kwsplat {
                    diags.push((
                        arg.value.loc.line,
                        arg.value.loc.column,
                        "positional argument cannot follow a named argument".into(),
                    ));
                }
            }
            walk_expr_extra(callee, scope, types, diags);
            for a in args {
                walk_expr_extra(&a.value, scope, types, diags);
            }
        }
        ExprKind::Member { object, .. } => walk_expr_extra(object, scope, types, diags),
        ExprKind::Index { object, index } => {
            walk_expr_extra(object, scope, types, diags);
            walk_expr_extra(index, scope, types, diags);
        }
        ExprKind::Slice {
            object,
            start,
            end,
            step,
        } => {
            walk_expr_extra(object, scope, types, diags);
            for part in [start, end, step].into_iter().flatten() {
                walk_expr_extra(part, scope, types, diags);
            }
        }
        ExprKind::TypeConvert { type_expr, value } => {
            walk_expr_extra(type_expr, scope, types, diags);
            walk_expr_extra(value, scope, types, diags);
        }
        ExprKind::List(xs)
        | ExprKind::Tuple(xs)
        | ExprKind::Set(xs)
        | ExprKind::ParBlock { exprs: xs } => {
            for e in xs {
                walk_expr_extra(e, scope, types, diags);
            }
        }
        ExprKind::IfThenElse {
            cond,
            then_expr,
            else_expr,
        } => {
            walk_expr_extra(cond, scope, types, diags);
            walk_expr_extra(then_expr, scope, types, diags);
            walk_expr_extra(else_expr, scope, types, diags);
        }
        ExprKind::Dict(entries) => {
            for (key, value) in entries {
                walk_expr_extra(key, scope, types, diags);
                walk_expr_extra(value, scope, types, diags);
            }
        }
        ExprKind::FString(parts) => {
            for part in parts {
                match part {
                    crate::ast::FStringPart::Expr(value)
                    | crate::ast::FStringPart::Formatted { expr: value, .. } => {
                        walk_expr_extra(value, scope, types, diags);
                    }
                    crate::ast::FStringPart::Text(_) => {}
                }
            }
        }
        ExprKind::ListComp {
            elem,
            items,
            guards,
        }
        | ExprKind::SetComp {
            elem,
            items,
            guards,
        }
        | ExprKind::GeneratorExp {
            elem,
            items,
            guards,
        } => {
            let mut inner = scope.clone();
            for item in items {
                walk_expr_extra(&item.iterable, &inner, types, diags);
                inner.extend(item.bound_names());
            }
            walk_expr_extra(elem, &inner, types, diags);
            for guard in guards {
                walk_expr_extra(guard, &inner, types, diags);
            }
        }
        ExprKind::DictComp {
            key,
            value,
            items,
            guards,
        } => {
            let mut inner = scope.clone();
            for item in items {
                walk_expr_extra(&item.iterable, &inner, types, diags);
                inner.extend(item.bound_names());
            }
            walk_expr_extra(key, &inner, types, diags);
            walk_expr_extra(value, &inner, types, diags);
            for guard in guards {
                walk_expr_extra(guard, &inner, types, diags);
            }
        }
        ExprKind::NamedAssign { value, .. } => walk_expr_extra(value, scope, types, diags),
        ExprKind::ParFor { items, body } => {
            let mut inner = scope.clone();
            for item in items {
                walk_expr_extra(&item.iterable, &inner, types, diags);
                inner.extend(item.bound_names());
            }
            walk_block_extra(body, &inner, types, diags);
        }
        ExprKind::Select { cases, else_block } => {
            for case in cases {
                walk_expr_extra(&case.event, scope, types, diags);
                let mut inner = scope.clone();
                if let Some(name) = &case.bind {
                    inner.insert(name.clone());
                }
                walk_block_extra(&case.body, &inner, types, diags);
            }
            if let Some(else_block) = else_block {
                walk_block_extra(else_block, scope, types, diags);
            }
        }
        ExprKind::Quote {
            hygienic_names,
            body,
            ..
        } => {
            let mut inner = scope.clone();
            inner.extend(hygienic_names.iter().cloned());
            walk_block_extra(body, &inner, types, diags);
        }
        ExprKind::Match {
            subject,
            cases,
            else_block,
        } => {
            walk_expr_extra(subject, scope, types, diags);
            for case in cases {
                walk_pattern_extra(&case.pattern, scope, types, diags);
                let mut inner = scope.clone();
                inner.extend(pattern_binding_names(&case.pattern));
                walk_block_extra(&case.body, &inner, types, diags);
            }
            if let Some(else_block) = else_block {
                walk_block_extra(else_block, scope, types, diags);
            }
        }
        _ => {}
    }
}

fn check_constant_failure(expr: &Expr, diags: &mut Vec<Diagnostic>) {
    if let ExprKind::Binary { op, right, .. } = &expr.kind
        && matches!(op, crate::ast::BinaryOp::Div | crate::ast::BinaryOp::Mod)
        && const_number(right).is_some_and(|number| number.is_zero())
    {
        diags.push((
            right.loc.line,
            right.loc.column,
            match op {
                crate::ast::BinaryOp::Div => "division by constant zero",
                _ => "modulo by constant zero",
            }
            .into(),
        ));
    }
    if let ExprKind::Index { object, index } = &expr.kind {
        let Some(index_value) = const_number(index).and_then(|number| number.to_i64()) else {
            return;
        };
        let length = match &object.kind {
            ExprKind::List(items) | ExprKind::Tuple(items) => Some(items.len()),
            ExprKind::String(text) => Some(text.chars().count()),
            ExprKind::Bytes(bytes) => Some(bytes.len()),
            _ => None,
        };
        if let Some(length) = length {
            let length = i64::try_from(length).unwrap_or(i64::MAX);
            if index_value < -length || index_value >= length {
                diags.push((
                    index.loc.line,
                    index.loc.column,
                    format!("constant index {index_value} is out of bounds for length {length}"),
                ));
            }
        }
    }
}

fn const_number(expr: &Expr) -> Option<crate::value::Num> {
    match &expr.kind {
        ExprKind::Number(literal) => crate::value::Num::from_literal(literal).ok(),
        ExprKind::Unary {
            op: crate::ast::UnaryOp::Neg,
            operand,
        } => Some(crate::value::neg_num(&const_number(operand)?)),
        _ => None,
    }
}

fn check_go_shared(operand: &Expr, outer: &HashSet<String>, diags: &mut Vec<Diagnostic>) {
    let mut locals = HashSet::new();
    let mut assigned = Vec::new();
    collect_go_assigns(operand, &mut locals, &mut assigned);
    for (line, col, name) in assigned {
        if outer.contains(&name) && !locals.contains(&name) {
            diags.push((
                line,
                col,
                format!("`go` captures and assigns shared `{name}`; use Channel, Mutex, or Atomic"),
            ));
        }
    }
}

fn collect_go_assigns(
    expr: &Expr,
    locals: &mut HashSet<String>,
    assigned: &mut Vec<(usize, usize, String)>,
) {
    match &expr.kind {
        ExprKind::DoFunc { body, params, .. } => {
            for p in params {
                locals.extend(p.bound_names());
            }
            collect_go_assigns_block(body, locals, assigned);
        }
        ExprKind::NamedAssign { name, value } => {
            assigned.push((expr.loc.line, expr.loc.column, name.clone()));
            collect_go_assigns(value, locals, assigned);
        }
        ExprKind::Call { callee, args } => {
            collect_go_assigns(callee, locals, assigned);
            for a in args {
                collect_go_assigns(&a.value, locals, assigned);
            }
        }
        ExprKind::Unary { operand, .. }
        | ExprKind::Handle { operand }
        | ExprKind::Go { operand }
        | ExprKind::Snap { operand }
        | ExprKind::Await { operand } => collect_go_assigns(operand, locals, assigned),
        ExprKind::Binary { left, right, .. } | ExprKind::Pipeline { left, right, .. } => {
            collect_go_assigns(left, locals, assigned);
            collect_go_assigns(right, locals, assigned);
        }
        _ => {}
    }
}

fn collect_go_assigns_block(
    body: &Block,
    locals: &mut HashSet<String>,
    assigned: &mut Vec<(usize, usize, String)>,
) {
    for st in body {
        match &st.stmt {
            Stmt::VarDecl { name, .. } => {
                locals.insert(name.clone());
            }
            Stmt::Assign {
                target: LValue::Name(n),
                ..
            } => {
                assigned.push((st.line, st.column, n.clone()));
            }
            Stmt::Block(b) => collect_go_assigns_block(b, locals, assigned),
            Stmt::If {
                then_block,
                elifs,
                else_block,
                ..
            } => {
                collect_go_assigns_block(then_block, locals, assigned);
                for (_, b) in elifs {
                    collect_go_assigns_block(b, locals, assigned);
                }
                if let Some(b) = else_block {
                    collect_go_assigns_block(b, locals, assigned);
                }
            }
            Stmt::While { body, .. } | Stmt::Loop { body, .. } => {
                collect_go_assigns_block(body, locals, assigned);
            }
            Stmt::For {
                body, else_block, ..
            } => {
                collect_go_assigns_block(body, locals, assigned);
                if let Some(else_block) = else_block {
                    collect_go_assigns_block(else_block, locals, assigned);
                }
            }
            Stmt::Expr(e) => collect_go_assigns(e, locals, assigned),
            _ => {}
        }
    }
}
