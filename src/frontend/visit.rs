//! Shared, exhaustive traversal of the language AST. This layer describes
//! syntax only; evaluation belongs to codegen and the VM.

use super::ast::*;

pub trait VisitMut {
    fn identifier(&mut self, _name: &mut String) {}
    fn expr(&mut self, expr: &mut Expr) {
        walk_expr(self, expr);
    }
    fn stmt(&mut self, stmt: &mut Stmt) {
        walk_stmt(self, stmt);
    }
}

pub fn block<V: VisitMut + ?Sized>(v: &mut V, block: &mut Block) {
    for located in block {
        v.stmt(&mut located.stmt);
    }
}

fn optional<V: VisitMut + ?Sized>(v: &mut V, expr: &mut Option<Expr>) {
    if let Some(expr) = expr {
        v.expr(expr);
    }
}

fn boxed<V: VisitMut + ?Sized>(v: &mut V, expr: &mut Option<Box<Expr>>) {
    if let Some(expr) = expr {
        v.expr(expr);
    }
}

pub fn params<V: VisitMut + ?Sized>(v: &mut V, params: &mut [FuncParam]) {
    for param in params {
        v.identifier(&mut param.name);
        if let Some(pattern) = &mut param.pattern {
            destruct(v, pattern);
        }
        optional(v, &mut param.type_expr);
        optional(v, &mut param.default_expr);
    }
}

fn type_params<V: VisitMut + ?Sized>(v: &mut V, params: &mut [(String, Option<Expr>)]) {
    for (name, bound) in params {
        v.identifier(name);
        optional(v, bound);
    }
}

fn fields<V: VisitMut + ?Sized>(v: &mut V, fields: &mut [StructField]) {
    for field in fields {
        optional(v, &mut field.type_expr);
        optional(v, &mut field.default_expr);
    }
}

fn items<V: VisitMut + ?Sized>(v: &mut V, items: &mut [ForItem]) {
    for item in items {
        v.identifier(&mut item.name);
        if let Some(pattern) = &mut item.pattern {
            destruct(v, pattern);
        }
        v.expr(&mut item.iterable);
    }
}

fn destruct<V: VisitMut + ?Sized>(v: &mut V, pattern: &mut DestructPattern) {
    match pattern {
        DestructPattern::Name(name) => v.identifier(name),
        DestructPattern::Discard => {}
        DestructPattern::Tuple(parts) | DestructPattern::List(parts) => {
            for part in parts {
                match part {
                    DestructElem::Pat(p) => destruct(v, p),
                    DestructElem::Rest(name) => v.identifier(name),
                    DestructElem::RestDiscard => {}
                }
            }
        }
        DestructPattern::Dict { entries, rest } => {
            for entry in entries {
                v.identifier(&mut entry.binding);
                optional(v, &mut entry.default);
            }
            if let Some(name) = rest {
                v.identifier(name);
            }
        }
    }
}

fn pattern<V: VisitMut + ?Sized>(v: &mut V, pat: &mut Pattern) {
    match pat {
        Pattern::Destruct(p) => destruct(v, p),
        Pattern::Bind(name) => v.identifier(name),
        Pattern::Value(expr) => v.expr(expr),
        Pattern::List(parts) | Pattern::Tuple(parts) => {
            for part in parts {
                match part {
                    PatternElem::Bind(name) => v.identifier(name),
                    PatternElem::Nested(p) => pattern(v, p),
                    PatternElem::Value(expr) => v.expr(expr),
                }
            }
        }
        Pattern::Struct { type_name, fields } => {
            v.identifier(type_name);
            for name in fields {
                v.identifier(name);
            }
        }
        Pattern::Or(parts) => {
            for p in parts {
                pattern(v, p);
            }
        }
        Pattern::Call { type_name, args } => {
            v.identifier(type_name);
            for p in args {
                pattern(v, p);
            }
        }
    }
}

fn cases<V: VisitMut + ?Sized>(v: &mut V, cases: &mut [MatchCase]) {
    for case in cases {
        pattern(v, &mut case.pattern);
        block(v, &mut case.body);
    }
}

fn lvalue<V: VisitMut + ?Sized>(v: &mut V, target: &mut LValue) {
    match target {
        LValue::Name(name) => v.identifier(name),
        LValue::Member { object, .. } => v.expr(object),
        LValue::Index { object, index } => {
            v.expr(object);
            v.expr(index);
        }
        LValue::Slice {
            object,
            start,
            end,
            step,
        } => {
            v.expr(object);
            boxed(v, start);
            boxed(v, end);
            boxed(v, step);
        }
    }
}

pub fn walk_expr<V: VisitMut + ?Sized>(v: &mut V, expr: &mut Expr) {
    match &mut expr.kind {
        ExprKind::Var(name) => v.identifier(name),
        ExprKind::Number(_)
        | ExprKind::String(_)
        | ExprKind::Bool(_)
        | ExprKind::None
        | ExprKind::Bytes(_)
        | ExprKind::Placeholder
        | ExprKind::Suspend => {}
        ExprKind::FString(parts) => {
            for part in parts {
                match part {
                    FStringPart::Expr(e) => v.expr(e),
                    FStringPart::Formatted { expr, .. } => v.expr(expr),
                    FStringPart::Text(_) => {}
                }
            }
        }
        ExprKind::Unary { operand, .. }
        | ExprKind::Handle { operand }
        | ExprKind::Go { operand }
        | ExprKind::Snap { operand }
        | ExprKind::TryPropagate { operand }
        | ExprKind::Await { operand } => v.expr(operand),
        ExprKind::Binary { left, right, .. } => {
            v.expr(left);
            v.expr(right);
        }
        ExprKind::Pipeline {
            left,
            right,
            pipe_name,
        } => {
            v.expr(left);
            v.identifier(pipe_name);
            v.expr(right);
        }
        ExprKind::Call { callee, args } => {
            v.expr(callee);
            for arg in args {
                v.expr(&mut arg.value);
            }
        }
        ExprKind::MacroCall { callee, args } => {
            v.expr(callee);
            for arg in args {
                std::sync::Arc::make_mut(&mut arg.node).visit_syntax_mut(v);
            }
        }
        ExprKind::Member { object, .. } => v.expr(object),
        ExprKind::Index { object, index } => {
            v.expr(object);
            v.expr(index);
        }
        ExprKind::Slice {
            object,
            start,
            end,
            step,
        } => {
            v.expr(object);
            boxed(v, start);
            boxed(v, end);
            boxed(v, step);
        }
        ExprKind::TypeConvert { type_expr, value } => {
            v.expr(type_expr);
            v.expr(value);
        }
        ExprKind::List(values)
        | ExprKind::Set(values)
        | ExprKind::Tuple(values)
        | ExprKind::ParBlock { exprs: values } => {
            for e in values {
                v.expr(e);
            }
        }
        ExprKind::Dict(entries) => {
            for (key, value) in entries {
                v.expr(key);
                v.expr(value);
            }
        }
        ExprKind::ListComp {
            elem,
            items: it,
            guards,
        }
        | ExprKind::SetComp {
            elem,
            items: it,
            guards,
        }
        | ExprKind::GeneratorExp {
            elem,
            items: it,
            guards,
        } => {
            items(v, it);
            for e in guards {
                v.expr(e);
            }
            v.expr(elem);
        }
        ExprKind::DictComp {
            key,
            value,
            items: it,
            guards,
        } => {
            items(v, it);
            for e in guards {
                v.expr(e);
            }
            v.expr(key);
            v.expr(value);
        }
        ExprKind::IfThenElse {
            cond,
            then_expr,
            else_expr,
        } => {
            v.expr(cond);
            v.expr(then_expr);
            v.expr(else_expr);
        }
        ExprKind::ParFor { items: it, body } => {
            items(v, it);
            block(v, body);
        }
        ExprKind::Select { cases, else_block } => {
            for case in cases {
                v.expr(&mut case.event);
                if let Some(name) = &mut case.bind {
                    v.identifier(name);
                }
                block(v, &mut case.body);
            }
            if let Some(body) = else_block {
                block(v, body);
            }
        }
        ExprKind::NamedAssign { name, value } => {
            v.identifier(name);
            v.expr(value);
        }
        ExprKind::DoFunc {
            params: ps,
            return_type,
            return_wrapper,
            body,
            ..
        } => {
            params(v, ps);
            boxed(v, return_type);
            boxed(v, return_wrapper);
            block(v, body);
        }
        ExprKind::Quote { bindings, body, .. } => {
            for binding in bindings {
                v.expr(binding);
            }
            block(v, body);
        }
        ExprKind::Match {
            subject,
            cases: cs,
            else_block,
        } => {
            v.expr(subject);
            cases(v, cs);
            if let Some(body) = else_block {
                block(v, body);
            }
        }
    }
}

pub fn walk_stmt<V: VisitMut + ?Sized>(v: &mut V, stmt: &mut Stmt) {
    match stmt {
        Stmt::VarDecl {
            name,
            type_expr,
            init,
            ..
        } => {
            v.identifier(name);
            optional(v, type_expr);
            optional(v, init);
        }
        Stmt::DestructDecl { pattern, init, .. } => {
            destruct(v, pattern);
            v.expr(init);
        }
        Stmt::DestructAssign { pattern, value } => {
            destruct(v, pattern);
            v.expr(value);
        }
        Stmt::Assign { target, value } => {
            lvalue(v, target);
            v.expr(value);
        }
        Stmt::FuncDecl {
            name,
            type_params: ts,
            params: ps,
            decorators,
            descriptors,
            return_type,
            return_wrapper,
            body,
            ..
        } => {
            v.identifier(name);
            type_params(v, ts);
            params(v, ps);
            for e in decorators {
                v.expr(e);
            }
            for d in descriptors {
                for e in &mut d.args {
                    v.expr(e);
                }
            }
            optional(v, return_type);
            optional(v, return_wrapper);
            block(v, body);
        }
        Stmt::ProtocolDecl { name, members, .. } => {
            v.identifier(name);
            for member in members {
                match member {
                    ProtocolMember::Method {
                        params: ps,
                        return_type,
                        ..
                    } => {
                        params(v, ps);
                        optional(v, return_type);
                    }
                    ProtocolMember::Field { type_expr, .. } => optional(v, type_expr),
                }
            }
        }
        Stmt::Return(e) | Stmt::Yield(e) => optional(v, e),
        Stmt::YieldFrom(e) | Stmt::Throw(e) | Stmt::Expr(e) => v.expr(e),
        Stmt::If {
            cond,
            then_block,
            elifs,
            else_block,
        } => {
            v.expr(cond);
            block(v, then_block);
            for (cond, body) in elifs {
                v.expr(cond);
                block(v, body);
            }
            if let Some(body) = else_block {
                block(v, body);
            }
        }
        Stmt::While { cond, body, .. } => {
            v.expr(cond);
            block(v, body);
        }
        Stmt::Loop { count, body, .. } => {
            optional(v, count);
            block(v, body);
        }
        Stmt::For {
            items: it,
            body,
            else_block,
            ..
        } => {
            items(v, it);
            block(v, body);
            if let Some(body) = else_block {
                block(v, body);
            }
        }
        Stmt::Break(_) | Stmt::Continue(_) | Stmt::Comment { .. } => {}
        Stmt::Block(body) | Stmt::Defer(body) => block(v, body),
        Stmt::Try {
            body,
            catches,
            else_block,
        } => {
            block(v, body);
            for catch in catches {
                if let CatchPattern::Bind { name, type_name } = &mut catch.pattern {
                    v.identifier(name);
                    if let Some(name) = type_name {
                        v.identifier(name);
                    }
                }
                block(v, &mut catch.body);
            }
            if let Some(body) = else_block {
                block(v, body);
            }
        }
        Stmt::Match {
            subject,
            cases: cs,
            else_block,
        } => {
            v.expr(subject);
            cases(v, cs);
            if let Some(body) = else_block {
                block(v, body);
            }
        }
        Stmt::Del(target) => match target {
            DelTarget::Name(name) => v.identifier(name),
            DelTarget::Member { object, .. } => v.expr(object),
            DelTarget::Index { object, index } => {
                v.expr(object);
                v.expr(index);
            }
        },
        Stmt::With {
            context,
            alias,
            body,
        } => {
            v.expr(context);
            if let Some(p) = alias {
                destruct(v, p);
            }
            block(v, body);
        }
        Stmt::Import { alias, .. } => {
            if let Some(name) = alias {
                v.identifier(name);
            }
        }
        Stmt::Use { items, .. } => {
            for item in items {
                let mut local = item.alias.clone().unwrap_or_else(|| item.name.clone());
                v.identifier(&mut local);
                if local != item.name || item.alias.is_some() {
                    item.alias = Some(local);
                }
            }
        }
        Stmt::StructDecl {
            name,
            type_params: ts,
            base,
            fields: fs,
            methods,
            layout,
            ..
        } => {
            v.identifier(name);
            type_params(v, ts);
            if let Some(name) = base {
                v.identifier(name);
            }
            fields(v, fs);
            optional(v, layout);
            for method in methods {
                params(v, &mut method.params);
                optional(v, &mut method.return_type);
                optional(v, &mut method.return_wrapper);
                block(v, &mut method.body);
            }
        }
        Stmt::MacroDecl {
            name, params, body, ..
        } => {
            v.identifier(name);
            for p in params {
                v.identifier(&mut p.name);
                optional(v, &mut p.type_expr);
            }
            block(v, body);
        }
        Stmt::FriendFuncDecl {
            name,
            params: ps,
            return_type,
            return_wrapper,
            body,
            ..
        } => {
            v.identifier(name);
            if let Some(ps) = ps {
                params(v, ps);
            }
            optional(v, return_type);
            optional(v, return_wrapper);
            if let Some(body) = body {
                block(v, body);
            }
        }
        Stmt::EnumDecl {
            name,
            members,
            methods,
            ..
        } => {
            v.identifier(name);
            for member in members {
                optional(v, &mut member.value);
            }
            for method in methods {
                params(v, &mut method.params);
                block(v, &mut method.body);
            }
        }
        Stmt::VariantDecl {
            name,
            type_params: ts,
            cases,
            ..
        } => {
            v.identifier(name);
            type_params(v, ts);
            for case in cases {
                fields(v, &mut case.fields);
            }
        }
    }
}
