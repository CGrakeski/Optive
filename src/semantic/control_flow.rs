//! 控制流检查：带标签循环、defer 限制、强类型赋值与 `?` 传播通道。

use std::collections::HashMap;

use crate::ast::{Block, Expr, ExprKind, LValue, Stmt};

use super::immutable::visit_destruct_defaults;
use super::type_names::{literal_type_name, type_ann_name, types_compatible};
use super::Diagnostic;

pub(super) fn check_strong_assignments(
    block: &Block,
    bindings: &mut HashMap<String, String>,
    diags: &mut Vec<Diagnostic>,
) {
    for located in block {
        match &located.stmt {
            Stmt::VarDecl {
                name,
                type_expr: Some(ty),
                type_strong: true,
                ..
            } => {
                if let Some(name_ty) = type_ann_name(ty) {
                    bindings.insert(name.clone(), name_ty);
                }
            }
            Stmt::Assign {
                target: LValue::Name(name),
                value,
            } => {
                if let (Some(expected), Some(actual)) =
                    (bindings.get(name), literal_type_name(value))
                {
                    if !types_compatible(expected, actual) {
                        diags.push((
                            value.loc.line,
                            value.loc.column,
                            format!(
                                "cannot assign {actual} to hard variable {name} of type {expected}"
                            ),
                        ));
                    }
                }
            }
            Stmt::FuncDecl { params, body, .. } => {
                let mut inner = HashMap::new();
                bind_strong_params(params, &mut inner);
                check_strong_assignments(body, &mut inner, diags);
            }
            Stmt::FriendFuncDecl {
                params: Some(params),
                body: Some(body),
                ..
            } => {
                let mut inner = HashMap::new();
                bind_strong_params(params, &mut inner);
                check_strong_assignments(body, &mut inner, diags);
            }
            Stmt::If {
                then_block,
                elifs,
                else_block,
                ..
            } => {
                check_strong_child(then_block, bindings, diags);
                for (_, body) in elifs {
                    check_strong_child(body, bindings, diags);
                }
                if let Some(body) = else_block {
                    check_strong_child(body, bindings, diags);
                }
            }
            Stmt::While { body, .. }
            | Stmt::Loop { body, .. }
            | Stmt::With { body, .. }
            | Stmt::Block(body)
            | Stmt::Defer(body) => check_strong_child(body, bindings, diags),
            Stmt::For {
                body, else_block, ..
            } => {
                check_strong_child(body, bindings, diags);
                if let Some(else_block) = else_block {
                    check_strong_child(else_block, bindings, diags);
                }
            }
            Stmt::Try {
                body,
                catches,
                else_block,
            } => {
                check_strong_child(body, bindings, diags);
                for catch in catches {
                    check_strong_child(&catch.body, bindings, diags);
                }
                if let Some(body) = else_block {
                    check_strong_child(body, bindings, diags);
                }
            }
            Stmt::Match {
                cases, else_block, ..
            } => {
                for case in cases {
                    check_strong_child(&case.body, bindings, diags);
                }
                if let Some(body) = else_block {
                    check_strong_child(body, bindings, diags);
                }
            }
            Stmt::StructDecl { methods, .. } => {
                for method in methods {
                    let mut inner = HashMap::new();
                    bind_strong_params(&method.params, &mut inner);
                    check_strong_assignments(&method.body, &mut inner, diags);
                }
            }
            Stmt::EnumDecl { methods, .. } => {
                for method in methods {
                    let mut inner = HashMap::new();
                    bind_strong_params(&method.params, &mut inner);
                    check_strong_assignments(&method.body, &mut inner, diags);
                }
            }
            _ => {}
        }
    }
}

fn check_strong_child(body: &Block, parent: &HashMap<String, String>, diags: &mut Vec<Diagnostic>) {
    let mut child = parent.clone();
    check_strong_assignments(body, &mut child, diags);
}

fn bind_strong_params(params: &[crate::ast::FuncParam], bindings: &mut HashMap<String, String>) {
    for param in params {
        if param.type_strong {
            if let Some(ty) = param.type_expr.as_ref().and_then(type_ann_name) {
                bindings.insert(param.name.clone(), ty);
            }
        }
    }
}

pub(super) fn check_control_flow(
    block: &Block,
    function_depth: usize,
    loop_stack: &[Option<String>],
    in_defer: bool,
    diags: &mut Vec<Diagnostic>,
) {
    for located in block {
        let invalid_defer_exit = in_defer
            && matches!(
                located.stmt,
                Stmt::Return(_)
                    | Stmt::Yield(_)
                    | Stmt::YieldFrom(_)
                    | Stmt::Break(_)
                    | Stmt::Continue(_)
            );
        if invalid_defer_exit {
            diags.push((
                located.line,
                located.column,
                "control flow cannot leave a defer body".into(),
            ));
            continue;
        }
        match &located.stmt {
            Stmt::Return(_) if function_depth == 0 => diags.push((
                located.line,
                located.column,
                "return is only valid inside a function".into(),
            )),
            Stmt::Yield(_) | Stmt::YieldFrom(_) if function_depth == 0 => diags.push((
                located.line,
                located.column,
                "yield is only valid inside a function".into(),
            )),
            Stmt::Break(None) | Stmt::Continue(None) if loop_stack.is_empty() => diags.push((
                located.line,
                located.column,
                "loop control is only valid inside a loop".into(),
            )),
            Stmt::Break(Some(label)) | Stmt::Continue(Some(label))
                if !loop_stack
                    .iter()
                    .any(|active| active.as_deref() == Some(label)) =>
            {
                diags.push((
                    located.line,
                    located.column,
                    format!("unknown loop label `{label}`"),
                ));
            }
            Stmt::FuncDecl { body, .. } | Stmt::MacroDecl { body, .. } => {
                check_control_flow(body, function_depth + 1, &[], false, diags);
            }
            Stmt::FriendFuncDecl {
                body: Some(body), ..
            } => check_control_flow(body, function_depth + 1, &[], false, diags),
            Stmt::If {
                then_block,
                elifs,
                else_block,
                ..
            } => {
                check_control_flow(then_block, function_depth, loop_stack, in_defer, diags);
                for (_, body) in elifs {
                    check_control_flow(body, function_depth, loop_stack, in_defer, diags);
                }
                if let Some(body) = else_block {
                    check_control_flow(body, function_depth, loop_stack, in_defer, diags);
                }
            }
            Stmt::While { label, body, .. } | Stmt::Loop { label, body, .. } => {
                check_loop_control_body(
                    label,
                    body,
                    loop_stack,
                    (function_depth, in_defer),
                    (located.line, located.column),
                    diags,
                );
            }
            Stmt::For {
                label,
                body,
                else_block,
                ..
            } => {
                check_loop_control_body(
                    label,
                    body,
                    loop_stack,
                    (function_depth, in_defer),
                    (located.line, located.column),
                    diags,
                );
                if let Some(else_block) = else_block {
                    check_control_flow(else_block, function_depth, loop_stack, in_defer, diags);
                }
            }
            Stmt::Defer(body) => check_control_flow(body, function_depth, loop_stack, true, diags),
            Stmt::Try {
                body,
                catches,
                else_block,
            } => {
                check_control_flow(body, function_depth, loop_stack, in_defer, diags);
                for catch in catches {
                    check_control_flow(&catch.body, function_depth, loop_stack, in_defer, diags);
                }
                if let Some(body) = else_block {
                    check_control_flow(body, function_depth, loop_stack, in_defer, diags);
                }
            }
            Stmt::Match {
                cases, else_block, ..
            } => {
                for case in cases {
                    check_control_flow(&case.body, function_depth, loop_stack, in_defer, diags);
                }
                if let Some(body) = else_block {
                    check_control_flow(body, function_depth, loop_stack, in_defer, diags);
                }
            }
            Stmt::With { body, .. } | Stmt::Block(body) => {
                check_control_flow(body, function_depth, loop_stack, in_defer, diags);
            }
            Stmt::StructDecl { methods, .. } => {
                for method in methods {
                    check_control_flow(&method.body, function_depth + 1, &[], false, diags);
                }
            }
            Stmt::EnumDecl { methods, .. } => {
                for method in methods {
                    check_control_flow(&method.body, function_depth + 1, &[], false, diags);
                }
            }
            _ => {}
        }
    }
}

fn check_loop_control_body(
    label: &Option<String>,
    body: &Block,
    loop_stack: &[Option<String>],
    flow: (usize, bool),
    location: (usize, usize),
    diags: &mut Vec<Diagnostic>,
) {
    let (function_depth, in_defer) = flow;
    if let Some(label) = label {
        if loop_stack
            .iter()
            .any(|active| active.as_deref() == Some(label))
        {
            diags.push((
                location.0,
                location.1,
                format!("shadowed loop label `{label}`"),
            ));
        }
    }
    let mut nested = loop_stack.to_vec();
    nested.push(label.clone());
    check_control_flow(body, function_depth, &nested, in_defer, diags);
}

pub(super) fn check_try_block(
    block: &Block,
    return_channel: Option<&str>,
    generator: bool,
    diags: &mut Vec<Diagnostic>,
) {
    for located in block {
        match &located.stmt {
            Stmt::FuncDecl {
                return_type,
                body,
                is_generator,
                ..
            } => check_try_block(
                body,
                return_type.as_ref().and_then(try_type_channel),
                *is_generator,
                diags,
            ),
            Stmt::FriendFuncDecl {
                return_type,
                body: Some(body),
                ..
            } => check_try_block(
                body,
                return_type.as_ref().and_then(try_type_channel),
                false,
                diags,
            ),
            Stmt::DestructDecl { pattern, init, .. }
            | Stmt::DestructAssign {
                pattern,
                value: init,
            } => {
                check_try_expr(init, return_channel, generator, diags);
                visit_destruct_defaults(pattern, &mut |expr| {
                    check_try_expr(expr, return_channel, generator, diags);
                });
            }
            Stmt::Return(Some(expr))
            | Stmt::Yield(Some(expr))
            | Stmt::YieldFrom(expr)
            | Stmt::Throw(expr)
            | Stmt::Expr(expr) => {
                check_try_expr(expr, return_channel, generator, diags);
            }
            Stmt::Assign { target, value } => {
                check_try_lvalue(target, return_channel, generator, diags);
                check_try_expr(value, return_channel, generator, diags);
            }
            Stmt::Del(target) => {
                check_try_del_target(target, return_channel, generator, diags);
            }
            Stmt::VarDecl {
                init: Some(expr), ..
            } => {
                check_try_expr(expr, return_channel, generator, diags);
            }
            Stmt::If {
                cond,
                then_block,
                elifs,
                else_block,
            } => {
                check_try_expr(cond, return_channel, generator, diags);
                check_try_block(then_block, return_channel, generator, diags);
                for (cond, body) in elifs {
                    check_try_expr(cond, return_channel, generator, diags);
                    check_try_block(body, return_channel, generator, diags);
                }
                if let Some(body) = else_block {
                    check_try_block(body, return_channel, generator, diags);
                }
            }
            Stmt::While { cond, body, .. } => {
                check_try_expr(cond, return_channel, generator, diags);
                check_try_block(body, return_channel, generator, diags);
            }
            Stmt::Loop { count, body, .. } => {
                if let Some(count) = count {
                    check_try_expr(count, return_channel, generator, diags);
                }
                check_try_block(body, return_channel, generator, diags);
            }
            Stmt::For {
                items,
                body,
                else_block,
                ..
            } => {
                for item in items {
                    check_try_expr(&item.iterable, return_channel, generator, diags);
                }
                check_try_block(body, return_channel, generator, diags);
                if let Some(else_block) = else_block {
                    check_try_block(else_block, return_channel, generator, diags);
                }
            }
            Stmt::Defer(body) | Stmt::Block(body) => {
                check_try_block(body, return_channel, generator, diags);
            }
            Stmt::Try {
                body,
                catches,
                else_block,
            } => {
                check_try_block(body, return_channel, generator, diags);
                for catch in catches {
                    check_try_block(&catch.body, return_channel, generator, diags);
                }
                if let Some(body) = else_block {
                    check_try_block(body, return_channel, generator, diags);
                }
            }
            Stmt::Match {
                subject,
                cases,
                else_block,
            } => {
                check_try_expr(subject, return_channel, generator, diags);
                for case in cases {
                    check_try_block(&case.body, return_channel, generator, diags);
                }
                if let Some(body) = else_block {
                    check_try_block(body, return_channel, generator, diags);
                }
            }
            Stmt::With { context, body, .. } => {
                check_try_expr(context, return_channel, generator, diags);
                check_try_block(body, return_channel, generator, diags);
            }
            Stmt::StructDecl { methods, .. } => {
                for method in methods {
                    check_try_block(
                        &method.body,
                        method.return_type.as_ref().and_then(try_type_channel),
                        false,
                        diags,
                    );
                }
            }
            Stmt::EnumDecl { methods, .. } => {
                for method in methods {
                    check_try_block(&method.body, None, false, diags);
                }
            }
            Stmt::MacroDecl { body, .. } => check_try_block(body, None, false, diags),
            _ => {}
        }
    }
}

fn check_try_lvalue(
    target: &LValue,
    return_channel: Option<&str>,
    generator: bool,
    diags: &mut Vec<Diagnostic>,
) {
    match target {
        LValue::Name(_) => {}
        LValue::Member { object, .. } => {
            check_try_expr(object, return_channel, generator, diags);
        }
        LValue::Index { object, index } => {
            check_try_expr(object, return_channel, generator, diags);
            check_try_expr(index, return_channel, generator, diags);
        }
        LValue::Slice {
            object,
            start,
            end,
            step,
        } => {
            check_try_expr(object, return_channel, generator, diags);
            for part in [start, end, step].into_iter().flatten() {
                check_try_expr(part, return_channel, generator, diags);
            }
        }
    }
}

fn check_try_del_target(
    target: &crate::ast::DelTarget,
    return_channel: Option<&str>,
    generator: bool,
    diags: &mut Vec<Diagnostic>,
) {
    match target {
        crate::ast::DelTarget::Name(_) => {}
        crate::ast::DelTarget::Member { object, .. } => {
            check_try_expr(object, return_channel, generator, diags);
        }
        crate::ast::DelTarget::Index { object, index } => {
            check_try_expr(object, return_channel, generator, diags);
            check_try_expr(index, return_channel, generator, diags);
        }
    }
}

fn try_type_channel(expr: &Expr) -> Option<&str> {
    match &expr.kind {
        ExprKind::Var(name) => {
            let leaf = crate::paths::last_segment(name);
            matches!(leaf, "Result" | "Option").then_some(leaf)
        }
        ExprKind::Member { field, .. } if matches!(field.as_str(), "Result" | "Option") => {
            Some(field)
        }
        _ => None,
    }
}

fn constructor_channel(expr: &Expr) -> Option<&str> {
    let ExprKind::Call { callee, .. } = &expr.kind else {
        return None;
    };
    let ExprKind::Member { object, .. } = &callee.kind else {
        return None;
    };
    try_type_channel(object)
}

fn check_try_expr(
    expr: &Expr,
    return_channel: Option<&str>,
    generator: bool,
    diags: &mut Vec<Diagnostic>,
) {
    if let ExprKind::TryPropagate { operand } = &expr.kind {
        let message = if generator {
            Some("? is not valid in a generator".to_string())
        } else if return_channel.is_none() {
            Some("? requires an enclosing function returning Result or Option".to_string())
        } else if let Some(actual) = constructor_channel(operand) {
            (Some(actual) != return_channel).then(|| {
                format!(
                    "cannot propagate {actual} from a function returning {}",
                    return_channel.unwrap_or_default()
                )
            })
        } else {
            literal_type_name(operand)
                .map(|actual| format!("? operand has type {actual}; expected Result or Option"))
        };
        if let Some(message) = message {
            diags.push((expr.loc.line, expr.loc.column, message));
        }
    }

    match &expr.kind {
        ExprKind::TryPropagate { operand }
        | ExprKind::Unary { operand, .. }
        | ExprKind::Handle { operand }
        | ExprKind::Go { operand }
        | ExprKind::Snap { operand }
        | ExprKind::Await { operand } => check_try_expr(operand, return_channel, generator, diags),
        ExprKind::Binary { left, right, .. } | ExprKind::Pipeline { left, right, .. } => {
            check_try_expr(left, return_channel, generator, diags);
            check_try_expr(right, return_channel, generator, diags);
        }
        ExprKind::Call { callee, args } => {
            check_try_expr(callee, return_channel, generator, diags);
            for arg in args {
                check_try_expr(&arg.value, return_channel, generator, diags);
            }
        }
        ExprKind::Member { object, .. } => check_try_expr(object, return_channel, generator, diags),
        ExprKind::Index { object, index } => {
            check_try_expr(object, return_channel, generator, diags);
            check_try_expr(index, return_channel, generator, diags);
        }
        ExprKind::Slice {
            object,
            start,
            end,
            step,
        } => {
            check_try_expr(object, return_channel, generator, diags);
            for part in [start, end, step].into_iter().flatten() {
                check_try_expr(part, return_channel, generator, diags);
            }
        }
        ExprKind::TypeConvert { type_expr, value } => {
            check_try_expr(type_expr, return_channel, generator, diags);
            check_try_expr(value, return_channel, generator, diags);
        }
        ExprKind::List(items)
        | ExprKind::Tuple(items)
        | ExprKind::Set(items)
        | ExprKind::ParBlock { exprs: items } => {
            for item in items {
                check_try_expr(item, return_channel, generator, diags);
            }
        }
        ExprKind::Dict(items) => {
            for (key, value) in items {
                check_try_expr(key, return_channel, generator, diags);
                check_try_expr(value, return_channel, generator, diags);
            }
        }
        ExprKind::FString(parts) => {
            for part in parts {
                match part {
                    crate::ast::FStringPart::Expr(value)
                    | crate::ast::FStringPart::Formatted { expr: value, .. } => {
                        check_try_expr(value, return_channel, generator, diags);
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
            check_try_expr(elem, return_channel, generator, diags);
            for item in items {
                check_try_expr(&item.iterable, return_channel, generator, diags);
            }
            for guard in guards {
                check_try_expr(guard, return_channel, generator, diags);
            }
        }
        ExprKind::DictComp {
            key,
            value,
            items,
            guards,
        } => {
            check_try_expr(key, return_channel, generator, diags);
            check_try_expr(value, return_channel, generator, diags);
            for item in items {
                check_try_expr(&item.iterable, return_channel, generator, diags);
            }
            for guard in guards {
                check_try_expr(guard, return_channel, generator, diags);
            }
        }
        ExprKind::ParFor { items, body } => {
            for item in items {
                check_try_expr(&item.iterable, return_channel, generator, diags);
            }
            check_try_block(body, return_channel, generator, diags);
        }
        ExprKind::Select { cases, else_block } => {
            for case in cases {
                check_try_expr(&case.event, return_channel, generator, diags);
                check_try_block(&case.body, return_channel, generator, diags);
            }
            if let Some(body) = else_block {
                check_try_block(body, return_channel, generator, diags);
            }
        }
        ExprKind::Quote { body, .. } => {
            check_try_block(body, None, false, diags);
        }
        ExprKind::IfThenElse {
            cond,
            then_expr,
            else_expr,
        } => {
            check_try_expr(cond, return_channel, generator, diags);
            check_try_expr(then_expr, return_channel, generator, diags);
            check_try_expr(else_expr, return_channel, generator, diags);
        }
        ExprKind::NamedAssign { value, .. } => {
            check_try_expr(value, return_channel, generator, diags);
        }
        ExprKind::DoFunc {
            return_type, body, ..
        } => check_try_block(
            body,
            return_type.as_deref().and_then(try_type_channel),
            crate::ast::block_has_yield(body),
            diags,
        ),
        ExprKind::Match {
            subject,
            cases,
            else_block,
        } => {
            check_try_expr(subject, return_channel, generator, diags);
            for case in cases {
                check_try_block(&case.body, return_channel, generator, diags);
            }
            if let Some(body) = else_block {
                check_try_block(body, return_channel, generator, diags);
            }
        }
        _ => {}
    }
}
