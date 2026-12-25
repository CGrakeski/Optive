//! 不可变绑定检查：直接赋值、解构赋值与闭包捕获重赋值。

use std::collections::HashMap;

use crate::ast::{Block, Expr, LValue, Stmt};

use super::Diagnostic;

pub(super) fn check_immutable_block(
    block: &Block,
    inherited: &HashMap<String, bool>,
    diags: &mut Vec<Diagnostic>,
) {
    let mut bindings = inherited.clone();
    for located in block {
        match &located.stmt {
            Stmt::VarDecl {
                name,
                is_const,
                is_var,
                ..
            } => {
                bindings.insert(name.clone(), *is_const || !*is_var);
            }
            Stmt::DestructDecl {
                pattern,
                is_const,
                is_var,
                ..
            } => {
                for name in destruct_binding_names(pattern) {
                    bindings.insert(name, *is_const || !*is_var);
                }
            }
            _ => {}
        }
    }
    // Ordinary statements only see bindings declared before them.  Keep the
    // pre-collected map above for function bodies, whose names are analyzed as
    // a whole scope and may capture a binding declared later in that scope.
    let mut visible = inherited.clone();
    for located in block {
        match &located.stmt {
            Stmt::Assign {
                target: LValue::Name(name),
                ..
            } => {
                check_immutable_name(name, located.line, located.column, &visible, diags);
            }
            Stmt::DestructAssign { pattern, .. } => {
                for name in destruct_binding_names(pattern) {
                    check_immutable_name(&name, located.line, located.column, &visible, diags);
                }
            }
            Stmt::FuncDecl { params, body, .. } => {
                let mut inner = bindings.clone();
                for param in params {
                    for name in param.bound_names() {
                        inner.insert(name, false);
                    }
                }
                check_immutable_block(body, &inner, diags);
            }
            Stmt::FriendFuncDecl {
                params,
                body: Some(body),
                ..
            } => {
                let mut inner = bindings.clone();
                if let Some(params) = params {
                    for param in params {
                        for name in param.bound_names() {
                            inner.insert(name, false);
                        }
                    }
                }
                check_immutable_block(body, &inner, diags);
            }
            Stmt::If {
                then_block,
                elifs,
                else_block,
                ..
            } => {
                check_immutable_block(then_block, &visible, diags);
                for (_, body) in elifs {
                    check_immutable_block(body, &visible, diags);
                }
                if let Some(body) = else_block {
                    check_immutable_block(body, &visible, diags);
                }
            }
            Stmt::While { body, .. }
            | Stmt::Loop { body, .. }
            | Stmt::With { body, .. }
            | Stmt::Block(body)
            | Stmt::Defer(body) => check_immutable_block(body, &visible, diags),
            Stmt::For {
                items,
                body,
                else_block,
                ..
            } => {
                let mut inner = visible.clone();
                for item in items {
                    for name in item.bound_names() {
                        inner.insert(name, false);
                    }
                }
                check_immutable_block(body, &inner, diags);
                if let Some(else_block) = else_block {
                    check_immutable_block(else_block, &visible, diags);
                }
            }
            Stmt::Try {
                body,
                catches,
                else_block,
            } => {
                check_immutable_block(body, &visible, diags);
                for catch in catches {
                    check_immutable_block(&catch.body, &visible, diags);
                }
                if let Some(body) = else_block {
                    check_immutable_block(body, &visible, diags);
                }
            }
            Stmt::Match {
                cases, else_block, ..
            } => {
                for case in cases {
                    check_immutable_block(&case.body, &visible, diags);
                }
                if let Some(body) = else_block {
                    check_immutable_block(body, &visible, diags);
                }
            }
            Stmt::StructDecl { methods, .. } => {
                for method in methods {
                    let mut inner = bindings.clone();
                    inner.insert("self".into(), false);
                    for param in &method.params {
                        for name in param.bound_names() {
                            inner.insert(name, false);
                        }
                    }
                    check_immutable_block(&method.body, &inner, diags);
                }
            }
            Stmt::EnumDecl { methods, .. } => {
                for method in methods {
                    let mut inner = bindings.clone();
                    inner.insert("self".into(), false);
                    for param in &method.params {
                        for name in param.bound_names() {
                            inner.insert(name, false);
                        }
                    }
                    check_immutable_block(&method.body, &inner, diags);
                }
            }
            _ => {}
        }
        match &located.stmt {
            Stmt::VarDecl {
                name,
                is_const,
                is_var,
                ..
            } => {
                visible.insert(name.clone(), *is_const || !*is_var);
            }
            Stmt::DestructDecl {
                pattern,
                is_const,
                is_var,
                ..
            } => {
                for name in destruct_binding_names(pattern) {
                    visible.insert(name, *is_const || !*is_var);
                }
            }
            _ => {}
        }
    }
}

fn check_immutable_name(
    name: &str,
    line: usize,
    column: usize,
    bindings: &HashMap<String, bool>,
    diags: &mut Vec<Diagnostic>,
) {
    if bindings.get(name).copied() == Some(true) {
        diags.push((
            line,
            column,
            format!("cannot assign to immutable binding `{name}`"),
        ));
    }
}

pub(super) fn destruct_binding_names(pattern: &crate::ast::DestructPattern) -> Vec<String> {
    use crate::ast::{DestructElem, DestructPattern};
    match pattern {
        DestructPattern::Name(name) => vec![name.clone()],
        DestructPattern::Discard => Vec::new(),
        DestructPattern::Tuple(items) | DestructPattern::List(items) => items
            .iter()
            .flat_map(|item| match item {
                DestructElem::Pat(pattern) => destruct_binding_names(pattern),
                DestructElem::Rest(name) => vec![name.clone()],
                DestructElem::RestDiscard => Vec::new(),
            })
            .collect(),
        DestructPattern::Dict { entries, rest } => entries
            .iter()
            .map(|entry| entry.binding.clone())
            .chain(rest.iter().cloned())
            .collect(),
    }
}

pub(super) fn visit_destruct_defaults(
    pattern: &crate::ast::DestructPattern,
    visitor: &mut impl FnMut(&Expr),
) {
    use crate::ast::{DestructElem, DestructPattern};
    match pattern {
        DestructPattern::Dict { entries, .. } => {
            for entry in entries {
                if let Some(default) = &entry.default {
                    visitor(default);
                }
            }
        }
        DestructPattern::Tuple(items) | DestructPattern::List(items) => {
            for item in items {
                if let DestructElem::Pat(pattern) = item {
                    visit_destruct_defaults(pattern, visitor);
                }
            }
        }
        DestructPattern::Name(_) | DestructPattern::Discard => {}
    }
}
