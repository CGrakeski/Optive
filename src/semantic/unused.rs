//! 未使用导入检查及其表达式/模式/左值使用遍历。

use std::collections::HashSet;

use crate::ast::{Block, Expr, ExprKind, LValue, Stmt};

use super::immutable::visit_destruct_defaults;
use super::Diagnostic;

pub(super) fn unused_imports(stmts: &Block, diags: &mut Vec<Diagnostic>) {
    let mut imports: Vec<(String, usize, usize)> = Vec::new();
    for st in stmts {
        match &st.stmt {
            Stmt::Import { path, alias, .. } => {
                let key = alias.as_deref().unwrap_or(path.as_str());
                let short = crate::paths::last_segment(key);
                imports.push((short.to_string(), st.line, st.column));
            }
            Stmt::Use { items, .. } => {
                for it in items {
                    let local = it.alias.as_deref().unwrap_or(it.name.as_str());
                    imports.push((local.to_string(), st.line, st.column));
                }
            }
            _ => {}
        }
    }
    if imports.is_empty() {
        return;
    }
    let mut used = HashSet::new();
    walk_block_uses(stmts, &mut used);
    for (name, line, col) in imports {
        if name.starts_with('_') {
            continue;
        }
        if !used.contains(&name) {
            diags.push((line, col, format!("unused import `{name}`")));
        }
    }
}

pub(super) fn walk_block_uses(stmts: &Block, used: &mut HashSet<String>) {
    for st in stmts {
        walk_stmt_uses(&st.stmt, used);
    }
}

fn walk_stmt_uses(stmt: &Stmt, used: &mut HashSet<String>) {
    match stmt {
        Stmt::VarDecl {
            init, type_expr, ..
        } => {
            if let Some(t) = type_expr {
                walk_expr_uses(t, used);
            }
            if let Some(e) = init {
                walk_expr_uses(e, used);
            }
        }
        Stmt::DestructDecl { pattern, init, .. } => {
            walk_expr_uses(init, used);
            visit_destruct_defaults(pattern, &mut |expr| walk_expr_uses(expr, used));
        }
        Stmt::Assign { target, value } => {
            walk_lvalue_uses(target, used);
            walk_expr_uses(value, used);
        }
        Stmt::DestructAssign { pattern, value } => {
            walk_expr_uses(value, used);
            visit_destruct_defaults(pattern, &mut |expr| walk_expr_uses(expr, used));
        }
        Stmt::FuncDecl {
            params,
            body,
            return_type,
            return_wrapper,
            type_params,
            descriptors,
            ..
        } => {
            for descriptor in descriptors {
                for arg in &descriptor.args {
                    walk_expr_uses(arg, used);
                }
            }
            for (_, bound) in type_params {
                if let Some(b) = bound {
                    walk_expr_uses(b, used);
                }
            }
            for p in params {
                if let Some(t) = &p.type_expr {
                    walk_expr_uses(t, used);
                }
                if let Some(d) = &p.default_expr {
                    walk_expr_uses(d, used);
                }
            }
            if let Some(t) = return_type {
                walk_expr_uses(t, used);
            }
            if let Some(t) = return_wrapper {
                walk_expr_uses(t, used);
            }
            walk_block_uses(body, used);
        }
        Stmt::FriendFuncDecl {
            params,
            body,
            return_type,
            return_wrapper,
            ..
        } => {
            if let Some(ps) = params {
                for p in ps {
                    if let Some(t) = &p.type_expr {
                        walk_expr_uses(t, used);
                    }
                }
            }
            if let Some(t) = return_type {
                walk_expr_uses(t, used);
            }
            if let Some(t) = return_wrapper {
                walk_expr_uses(t, used);
            }
            if let Some(b) = body {
                walk_block_uses(b, used);
            }
        }
        Stmt::Return(e) | Stmt::Yield(e) => {
            if let Some(e) = e {
                walk_expr_uses(e, used);
            }
        }
        Stmt::YieldFrom(e) | Stmt::Throw(e) | Stmt::Expr(e) => walk_expr_uses(e, used),
        Stmt::If {
            cond,
            then_block,
            elifs,
            else_block,
        } => {
            walk_expr_uses(cond, used);
            walk_block_uses(then_block, used);
            for (c, b) in elifs {
                walk_expr_uses(c, used);
                walk_block_uses(b, used);
            }
            if let Some(b) = else_block {
                walk_block_uses(b, used);
            }
        }
        Stmt::While { cond, body, .. } => {
            walk_expr_uses(cond, used);
            walk_block_uses(body, used);
        }
        Stmt::Loop { count, body, .. } => {
            if let Some(c) = count {
                walk_expr_uses(c, used);
            }
            walk_block_uses(body, used);
        }
        Stmt::For {
            items,
            body,
            else_block,
            ..
        } => {
            for it in items {
                walk_expr_uses(&it.iterable, used);
            }
            walk_block_uses(body, used);
            if let Some(else_block) = else_block {
                walk_block_uses(else_block, used);
            }
        }
        Stmt::Try {
            body,
            catches,
            else_block,
        } => {
            walk_block_uses(body, used);
            for c in catches {
                walk_block_uses(&c.body, used);
            }
            if let Some(b) = else_block {
                walk_block_uses(b, used);
            }
        }
        Stmt::Match {
            subject,
            cases,
            else_block,
        } => {
            walk_expr_uses(subject, used);
            for c in cases {
                walk_pattern_uses(&c.pattern, used);
                walk_block_uses(&c.body, used);
            }
            if let Some(b) = else_block {
                walk_block_uses(b, used);
            }
        }
        Stmt::With { context, body, .. } => {
            walk_expr_uses(context, used);
            walk_block_uses(body, used);
        }
        Stmt::StructDecl {
            fields,
            methods,
            layout,
            type_params,
            ..
        } => {
            for (_, bound) in type_params {
                if let Some(b) = bound {
                    walk_expr_uses(b, used);
                }
            }
            if let Some(l) = layout {
                walk_expr_uses(l, used);
            }
            for f in fields {
                if let Some(t) = &f.type_expr {
                    walk_expr_uses(t, used);
                }
                if let Some(d) = &f.default_expr {
                    walk_expr_uses(d, used);
                }
            }
            for m in methods {
                walk_block_uses(&m.body, used);
            }
        }
        Stmt::EnumDecl {
            methods, members, ..
        } => {
            for mem in members {
                if let Some(v) = &mem.value {
                    walk_expr_uses(v, used);
                }
            }
            for m in methods {
                walk_block_uses(&m.body, used);
            }
        }
        Stmt::VariantDecl { type_params, .. } => {
            for (_, bound) in type_params {
                if let Some(b) = bound {
                    walk_expr_uses(b, used);
                }
            }
        }
        Stmt::MacroDecl { body, .. } => walk_block_uses(body, used),
        Stmt::Block(b) | Stmt::Defer(b) => walk_block_uses(b, used),
        Stmt::Del(t) => match t {
            crate::ast::DelTarget::Name(n) => {
                used.insert(n.clone());
            }
            crate::ast::DelTarget::Member { object, .. }
            | crate::ast::DelTarget::Index { object, .. } => walk_expr_uses(object, used),
        },
        Stmt::Import { .. }
        | Stmt::Use { .. }
        | Stmt::ProtocolDecl { .. }
        | Stmt::Break(_)
        | Stmt::Continue(_)
        | Stmt::Comment { .. } => {}
    }
}

fn walk_pattern_uses(pattern: &crate::ast::Pattern, used: &mut HashSet<String>) {
    use crate::ast::{Pattern, PatternElem};
    match pattern {
        Pattern::Bind(_) => {}
        Pattern::Value(expr) => walk_expr_uses(expr, used),
        Pattern::List(items) | Pattern::Tuple(items) => {
            for item in items {
                match item {
                    PatternElem::Bind(_) => {}
                    PatternElem::Nested(nested) => walk_pattern_uses(nested, used),
                    PatternElem::Value(expr) => walk_expr_uses(expr, used),
                }
            }
        }
        Pattern::Struct { type_name, .. } => {
            if let Some(root) = type_name.split('.').next() {
                used.insert(root.to_string());
            }
        }
        Pattern::Call { type_name, args } => {
            if let Some(root) = type_name.split('.').next() {
                used.insert(root.to_string());
            }
            for arg in args {
                walk_pattern_uses(arg, used);
            }
        }
        Pattern::Or(patterns) => {
            for nested in patterns {
                walk_pattern_uses(nested, used);
            }
        }
        Pattern::Destruct(pattern) => {
            visit_destruct_defaults(pattern, &mut |expr| walk_expr_uses(expr, used));
        }
    }
}

fn walk_lvalue_uses(lv: &LValue, used: &mut HashSet<String>) {
    match lv {
        LValue::Name(_) => {}
        LValue::Member { object, .. } => walk_expr_uses(object, used),
        LValue::Index { object, index } => {
            walk_expr_uses(object, used);
            walk_expr_uses(index, used);
        }
        LValue::Slice {
            object,
            start,
            end,
            step,
        } => {
            walk_expr_uses(object, used);
            if let Some(s) = start {
                walk_expr_uses(s, used);
            }
            if let Some(e) = end {
                walk_expr_uses(e, used);
            }
            if let Some(s) = step {
                walk_expr_uses(s, used);
            }
        }
    }
}

fn walk_expr_uses(expr: &Expr, used: &mut HashSet<String>) {
    match &expr.kind {
        ExprKind::Var(n) => {
            used.insert(n.clone());
        }
        ExprKind::Unary { operand, .. }
        | ExprKind::Handle { operand }
        | ExprKind::Go { operand }
        | ExprKind::Snap { operand }
        | ExprKind::Await { operand }
        | ExprKind::TryPropagate { operand } => walk_expr_uses(operand, used),
        ExprKind::TypeConvert { type_expr, value } => {
            walk_expr_uses(type_expr, used);
            walk_expr_uses(value, used);
        }
        ExprKind::Binary { left, right, .. } | ExprKind::Pipeline { left, right, .. } => {
            walk_expr_uses(left, used);
            walk_expr_uses(right, used);
        }
        ExprKind::Call { callee, args } => {
            walk_expr_uses(callee, used);
            for a in args {
                walk_expr_uses(&a.value, used);
            }
        }
        ExprKind::Member { object, .. } => walk_expr_uses(object, used),
        ExprKind::Index { object, index } => {
            walk_expr_uses(object, used);
            walk_expr_uses(index, used);
        }
        ExprKind::Slice {
            object,
            start,
            end,
            step,
        } => {
            walk_expr_uses(object, used);
            if let Some(s) = start {
                walk_expr_uses(s, used);
            }
            if let Some(e) = end {
                walk_expr_uses(e, used);
            }
            if let Some(s) = step {
                walk_expr_uses(s, used);
            }
        }
        ExprKind::List(xs) | ExprKind::Tuple(xs) | ExprKind::Set(xs) => {
            for e in xs {
                walk_expr_uses(e, used);
            }
        }
        ExprKind::Dict(pairs) => {
            for (k, v) in pairs {
                walk_expr_uses(k, used);
                walk_expr_uses(v, used);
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
            walk_expr_uses(elem, used);
            for it in items {
                walk_expr_uses(&it.iterable, used);
            }
            for g in guards {
                walk_expr_uses(g, used);
            }
        }
        ExprKind::DictComp {
            key,
            value,
            items,
            guards,
        } => {
            walk_expr_uses(key, used);
            walk_expr_uses(value, used);
            for it in items {
                walk_expr_uses(&it.iterable, used);
            }
            for g in guards {
                walk_expr_uses(g, used);
            }
        }
        ExprKind::IfThenElse {
            cond,
            then_expr,
            else_expr,
        } => {
            walk_expr_uses(cond, used);
            walk_expr_uses(then_expr, used);
            walk_expr_uses(else_expr, used);
        }
        ExprKind::DoFunc { body, params, .. } => {
            for p in params {
                if let Some(t) = &p.type_expr {
                    walk_expr_uses(t, used);
                }
            }
            walk_block_uses(body, used);
        }
        ExprKind::ParFor { items, body } => {
            for it in items {
                walk_expr_uses(&it.iterable, used);
            }
            walk_block_uses(body, used);
        }
        ExprKind::ParBlock { exprs } => {
            for e in exprs {
                walk_expr_uses(e, used);
            }
        }
        ExprKind::Select { cases, else_block } => {
            for c in cases {
                walk_expr_uses(&c.event, used);
                walk_block_uses(&c.body, used);
            }
            if let Some(b) = else_block {
                walk_block_uses(b, used);
            }
        }
        ExprKind::Quote { body, .. } => {
            walk_block_uses(body, used);
        }
        ExprKind::Match {
            subject,
            cases,
            else_block,
        } => {
            walk_expr_uses(subject, used);
            for c in cases {
                walk_pattern_uses(&c.pattern, used);
                walk_block_uses(&c.body, used);
            }
            if let Some(b) = else_block {
                walk_block_uses(b, used);
            }
        }
        ExprKind::NamedAssign { value, .. } => walk_expr_uses(value, used),
        ExprKind::FString(parts) => {
            for p in parts {
                match p {
                    crate::ast::FStringPart::Expr(e)
                    | crate::ast::FStringPart::Formatted { expr: e, .. } => walk_expr_uses(e, used),
                    crate::ast::FStringPart::Text(_) => {}
                }
            }
        }
        ExprKind::Placeholder
        | ExprKind::Suspend
        | ExprKind::Number(_)
        | ExprKind::String(_)
        | ExprKind::Bool(_)
        | ExprKind::None
        | ExprKind::Bytes(_) => {}
        ExprKind::MacroCall { .. } | ExprKind::QuoteToken { .. } | ExprKind::Const(_) => {}
    }
}
