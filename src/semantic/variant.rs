//! variant match 检查：穷尽性、未知/重复 case，以及已知 variant 值的类型传播。

use std::collections::{HashMap, HashSet};

use crate::ast::{Block, Expr, ExprKind, LValue, Stmt};

use super::Diagnostic;
use super::immutable::visit_destruct_defaults;
use super::type_names::type_ann_name;

#[derive(Clone, Debug)]
pub(super) struct VariantShape {
    cases: HashSet<String>,
}

/// Check only matches whose subject type can be established without executing
/// user code. Unknown/dynamic patterns suppress exhaustiveness diagnostics, so
/// this pass remains useful in a dynamic language without inventing certainty.
pub(super) fn check_variant_matches(
    block: &Block,
    inherited_variants: &HashMap<String, VariantShape>,
    inherited_values: &HashMap<String, String>,
    diags: &mut Vec<Diagnostic>,
) {
    let mut variants = inherited_variants.clone();
    for located in block {
        if let Stmt::VariantDecl { name, cases, .. } = &located.stmt {
            variants.insert(
                name.clone(),
                VariantShape {
                    cases: cases.iter().map(|case| case.name.clone()).collect(),
                },
            );
        }
    }

    let mut values = inherited_values.clone();
    for located in block {
        match &located.stmt {
            Stmt::VarDecl {
                name,
                type_expr,
                init,
                ..
            } => {
                if let Some(init) = init {
                    check_variant_expr(init, &variants, &values, diags);
                }
                let inferred = type_expr
                    .as_ref()
                    .and_then(type_ann_name)
                    .filter(|name| variants.contains_key(name))
                    .or_else(|| {
                        init.as_ref()
                            .and_then(|expr| known_variant_type(expr, &variants, &values))
                    });
                if let Some(variant) = inferred {
                    values.insert(name.clone(), variant);
                } else {
                    values.remove(name);
                }
            }
            Stmt::Assign {
                target: LValue::Name(name),
                value,
            } => {
                check_variant_expr(value, &variants, &values, diags);
                if let Some(variant) = known_variant_type(value, &variants, &values) {
                    values.insert(name.clone(), variant);
                } else {
                    values.remove(name);
                }
            }
            Stmt::FuncDecl { params, body, .. } => {
                let mut inner = HashMap::new();
                bind_variant_params(params, &variants, &mut inner);
                check_variant_matches(body, &variants, &inner, diags);
            }
            Stmt::FriendFuncDecl {
                params,
                body: Some(body),
                ..
            } => {
                let mut inner = HashMap::new();
                if let Some(params) = params {
                    bind_variant_params(params, &variants, &mut inner);
                }
                check_variant_matches(body, &variants, &inner, diags);
            }
            Stmt::Match {
                subject,
                cases,
                else_block,
            } => {
                check_variant_expr(subject, &variants, &values, diags);
                check_one_variant_match(
                    subject,
                    cases,
                    else_block.is_some(),
                    (located.line, located.column),
                    &variants,
                    &values,
                    diags,
                );
                for case in cases {
                    check_variant_matches(&case.body, &variants, &values, diags);
                }
                if let Some(body) = else_block {
                    check_variant_matches(body, &variants, &values, diags);
                }
            }
            Stmt::If {
                cond,
                then_block,
                elifs,
                else_block,
            } => {
                check_variant_expr(cond, &variants, &values, diags);
                check_variant_matches(then_block, &variants, &values, diags);
                for (cond, body) in elifs {
                    check_variant_expr(cond, &variants, &values, diags);
                    check_variant_matches(body, &variants, &values, diags);
                }
                if let Some(body) = else_block {
                    check_variant_matches(body, &variants, &values, diags);
                }
            }
            Stmt::While { cond, body, .. } => {
                check_variant_expr(cond, &variants, &values, diags);
                check_variant_matches(body, &variants, &values, diags);
            }
            Stmt::Loop { count, body, .. } => {
                if let Some(count) = count {
                    check_variant_expr(count, &variants, &values, diags);
                }
                check_variant_matches(body, &variants, &values, diags);
            }
            Stmt::For {
                items,
                body,
                else_block,
                ..
            } => {
                for item in items {
                    check_variant_expr(&item.iterable, &variants, &values, diags);
                }
                check_variant_matches(body, &variants, &values, diags);
                if let Some(else_block) = else_block {
                    check_variant_matches(else_block, &variants, &values, diags);
                }
            }
            Stmt::Try {
                body,
                catches,
                else_block,
            } => {
                check_variant_matches(body, &variants, &values, diags);
                for catch in catches {
                    check_variant_matches(&catch.body, &variants, &values, diags);
                }
                if let Some(body) = else_block {
                    check_variant_matches(body, &variants, &values, diags);
                }
            }
            Stmt::With { context, body, .. } => {
                check_variant_expr(context, &variants, &values, diags);
                check_variant_matches(body, &variants, &values, diags);
            }
            Stmt::Block(body) | Stmt::Defer(body) => {
                check_variant_matches(body, &variants, &values, diags);
            }
            Stmt::StructDecl { methods, .. } => {
                for method in methods {
                    let mut inner = HashMap::new();
                    bind_variant_params(&method.params, &variants, &mut inner);
                    check_variant_matches(&method.body, &variants, &inner, diags);
                }
            }
            Stmt::EnumDecl { methods, .. } => {
                for method in methods {
                    let mut inner = HashMap::new();
                    bind_variant_params(&method.params, &variants, &mut inner);
                    check_variant_matches(&method.body, &variants, &inner, diags);
                }
            }
            Stmt::DestructDecl { pattern, init, .. }
            | Stmt::DestructAssign {
                pattern,
                value: init,
            } => {
                check_variant_expr(init, &variants, &values, diags);
                visit_destruct_defaults(pattern, &mut |expr| {
                    check_variant_expr(expr, &variants, &values, diags);
                });
            }
            Stmt::Return(Some(expr))
            | Stmt::Yield(Some(expr))
            | Stmt::YieldFrom(expr)
            | Stmt::Throw(expr)
            | Stmt::Expr(expr) => {
                check_variant_expr(expr, &variants, &values, diags);
            }
            _ => {}
        }
    }
}

fn bind_variant_params(
    params: &[crate::ast::FuncParam],
    variants: &HashMap<String, VariantShape>,
    values: &mut HashMap<String, String>,
) {
    for param in params {
        if let Some(name) = param
            .type_expr
            .as_ref()
            .and_then(type_ann_name)
            .filter(|name| variants.contains_key(name))
        {
            values.insert(param.name.clone(), name);
        }
    }
}

fn known_variant_type(
    expr: &Expr,
    variants: &HashMap<String, VariantShape>,
    values: &HashMap<String, String>,
) -> Option<String> {
    match &expr.kind {
        ExprKind::Var(name) => values.get(name).cloned(),
        ExprKind::Call { callee, .. } => match &callee.kind {
            ExprKind::Var(name) if variants.contains_key(name) => Some(name.clone()),
            ExprKind::Member { object, field } => {
                let ExprKind::Var(name) = &object.kind else {
                    return None;
                };
                variants
                    .get(name)
                    .is_some_and(|shape| shape.cases.contains(field))
                    .then(|| name.clone())
            }
            _ => None,
        },
        ExprKind::IfThenElse {
            then_expr,
            else_expr,
            ..
        } => {
            let left = known_variant_type(then_expr, variants, values)?;
            (known_variant_type(else_expr, variants, values).as_deref() == Some(&left))
                .then_some(left)
        }
        _ => None,
    }
}

fn check_one_variant_match(
    subject: &Expr,
    cases: &[crate::ast::MatchCase],
    has_else: bool,
    location: (usize, usize),
    variants: &HashMap<String, VariantShape>,
    values: &HashMap<String, String>,
    diags: &mut Vec<Diagnostic>,
) {
    let (line, column) = location;
    let Some(variant) = known_variant_type(subject, variants, values) else {
        return;
    };
    let Some(shape) = variants.get(&variant) else {
        return;
    };
    let mut handled = HashSet::new();
    let mut all_known = true;
    for case in cases {
        let Some(names) = variant_pattern_cases(&case.pattern, &variant) else {
            all_known = false;
            continue;
        };
        for name in names {
            if !shape.cases.contains(&name) {
                all_known = false;
                diags.push((
                    line,
                    column,
                    format!("unknown variant case `{variant}.{name}`"),
                ));
            } else if !handled.insert(name.clone()) {
                diags.push((
                    line,
                    column,
                    format!("duplicate match case `{variant}.{name}`"),
                ));
            }
        }
    }
    if !has_else && all_known {
        let mut missing: Vec<_> = shape.cases.difference(&handled).cloned().collect();
        missing.sort();
        if !missing.is_empty() {
            diags.push((
                line,
                column,
                format!(
                    "non-exhaustive match for variant `{variant}`; missing: {}",
                    missing.join(", ")
                ),
            ));
        }
    }
}

fn variant_pattern_cases(pattern: &crate::ast::Pattern, variant: &str) -> Option<Vec<String>> {
    use crate::ast::Pattern;
    match pattern {
        Pattern::Call { type_name, .. } => type_name
            .strip_prefix(variant)
            .and_then(|suffix| suffix.strip_prefix('.'))
            .filter(|suffix| !suffix.is_empty() && !suffix.contains('.'))
            .map(|name| vec![name.to_string()]),
        Pattern::Or(patterns) => {
            let mut names = Vec::new();
            for pattern in patterns {
                names.extend(variant_pattern_cases(pattern, variant)?);
            }
            Some(names)
        }
        Pattern::Bind(_) => None,
        _ => None,
    }
}

fn check_variant_expr(
    expr: &Expr,
    variants: &HashMap<String, VariantShape>,
    values: &HashMap<String, String>,
    diags: &mut Vec<Diagnostic>,
) {
    match &expr.kind {
        ExprKind::Match {
            subject,
            cases,
            else_block,
        } => {
            check_one_variant_match(
                subject,
                cases,
                else_block.is_some(),
                (expr.loc.line, expr.loc.column),
                variants,
                values,
                diags,
            );
            check_variant_expr(subject, variants, values, diags);
            for case in cases {
                check_variant_matches(&case.body, variants, values, diags);
            }
            if let Some(body) = else_block {
                check_variant_matches(body, variants, values, diags);
            }
        }
        ExprKind::Unary { operand, .. }
        | ExprKind::Handle { operand }
        | ExprKind::Go { operand }
        | ExprKind::Snap { operand }
        | ExprKind::Await { operand }
        | ExprKind::TryPropagate { operand }
        | ExprKind::Member {
            object: operand, ..
        }
        | ExprKind::NamedAssign { value: operand, .. } => {
            check_variant_expr(operand, variants, values, diags);
        }
        ExprKind::Binary { left, right, .. } | ExprKind::Pipeline { left, right, .. } => {
            check_variant_expr(left, variants, values, diags);
            check_variant_expr(right, variants, values, diags);
        }
        ExprKind::Call { callee, args } => {
            check_variant_expr(callee, variants, values, diags);
            for arg in args {
                check_variant_expr(&arg.value, variants, values, diags);
            }
        }
        ExprKind::Index { object, index } => {
            check_variant_expr(object, variants, values, diags);
            check_variant_expr(index, variants, values, diags);
        }
        ExprKind::Slice {
            object,
            start,
            end,
            step,
        } => {
            check_variant_expr(object, variants, values, diags);
            for part in [start, end, step].into_iter().flatten() {
                check_variant_expr(part, variants, values, diags);
            }
        }
        ExprKind::TypeConvert { type_expr, value } => {
            check_variant_expr(type_expr, variants, values, diags);
            check_variant_expr(value, variants, values, diags);
        }
        ExprKind::List(items)
        | ExprKind::Tuple(items)
        | ExprKind::Set(items)
        | ExprKind::ParBlock { exprs: items } => {
            for item in items {
                check_variant_expr(item, variants, values, diags);
            }
        }
        ExprKind::Dict(items) => {
            for (key, value) in items {
                check_variant_expr(key, variants, values, diags);
                check_variant_expr(value, variants, values, diags);
            }
        }
        ExprKind::IfThenElse {
            cond,
            then_expr,
            else_expr,
        } => {
            check_variant_expr(cond, variants, values, diags);
            check_variant_expr(then_expr, variants, values, diags);
            check_variant_expr(else_expr, variants, values, diags);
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
            check_variant_expr(elem, variants, values, diags);
            for item in items {
                check_variant_expr(&item.iterable, variants, values, diags);
            }
            for guard in guards {
                check_variant_expr(guard, variants, values, diags);
            }
        }
        ExprKind::DictComp {
            key,
            value,
            items,
            guards,
        } => {
            check_variant_expr(key, variants, values, diags);
            check_variant_expr(value, variants, values, diags);
            for item in items {
                check_variant_expr(&item.iterable, variants, values, diags);
            }
            for guard in guards {
                check_variant_expr(guard, variants, values, diags);
            }
        }
        ExprKind::DoFunc { params, body, .. } => {
            let mut inner = values.clone();
            bind_variant_params(params, variants, &mut inner);
            check_variant_matches(body, variants, &inner, diags);
        }
        ExprKind::ParFor { items, body } => {
            for item in items {
                check_variant_expr(&item.iterable, variants, values, diags);
            }
            check_variant_matches(body, variants, values, diags);
        }
        ExprKind::Select { cases, else_block } => {
            for case in cases {
                check_variant_expr(&case.event, variants, values, diags);
                check_variant_matches(&case.body, variants, values, diags);
            }
            if let Some(body) = else_block {
                check_variant_matches(body, variants, values, diags);
            }
        }
        ExprKind::Quote { body, .. } => {
            check_variant_matches(body, variants, values, diags);
        }
        ExprKind::FString(parts) => {
            for part in parts {
                match part {
                    crate::ast::FStringPart::Expr(part_expr)
                    | crate::ast::FStringPart::Formatted {
                        expr: part_expr, ..
                    } => check_variant_expr(part_expr, variants, values, diags),
                    crate::ast::FStringPart::Text(_) => {}
                }
            }
        }
        ExprKind::Placeholder
        | ExprKind::Suspend
        | ExprKind::Var(_)
        | ExprKind::Number(_)
        | ExprKind::String(_)
        | ExprKind::Bool(_)
        | ExprKind::None
        | ExprKind::Bytes(_) => {}
        ExprKind::MacroCall { .. } | ExprKind::QuoteToken { .. } | ExprKind::Const(_) => {}
    }
}
