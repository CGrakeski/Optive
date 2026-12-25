//! AST 与运行时 AST 节点之间的双向转换：`ast_from_*` / `ast_to_*` 与反向源码输出。

use std::sync::Arc;

use crate::ast::{
    Block, CallArg, CatchClause, CatchPattern, Expr, ExprKind, ForItem, LValue, LocatedStmt,
    MatchCase, Pattern, PatternElem, Stmt, Visibility,
};
use crate::error::RuntimeError;
use crate::parser::Parser;
use crate::value::Value;
use crate::Result;

use super::ops::{binary_op_text, parse_binary_op, parse_unary_op, unary_op_text};
use super::{default_node, AstCallArg, AstNodeKind, AstSyntax, RuntimeAstNode};

pub fn value_as_ast(v: &Value) -> Result<RuntimeAstNode> {
    match v {
        Value::RuntimeAst(n) => Ok((**n).clone()),
        other => Err(RuntimeError::msg(format!(
            "expected AST, got {}",
            other.type_name()
        ))),
    }
}

pub fn ast_from_expr(expr: &Expr) -> RuntimeAstNode {
    let mut node = ast_from_expr_view(expr);
    node.line = expr.loc.line;
    node.syntax = Some(Arc::new(AstSyntax::Expr(expr.clone())));
    node
}

pub fn ast_from_stmt(stmt: &Stmt) -> RuntimeAstNode {
    let mut node = ast_from_stmt_view(stmt);
    node.syntax = Some(Arc::new(AstSyntax::Stmt(Box::new(stmt.clone()))));
    node
}

pub fn ast_from_block(block: &Block) -> RuntimeAstNode {
    let mut node = ast_from_block_view(block);
    node.syntax = Some(Arc::new(AstSyntax::Block(block.clone())));
    node
}

fn ast_from_expr_view(expr: &Expr) -> RuntimeAstNode {
    match &expr.kind {
        ExprKind::Number(n) => RuntimeAstNode {
            kind: AstNodeKind::Number,
            text: n.clone(),
            ..default_node()
        },
        ExprKind::String(s) => RuntimeAstNode {
            kind: AstNodeKind::String,
            text: s.clone(),
            ..default_node()
        },
        ExprKind::FString(parts) => {
            let mut children = Vec::new();
            for part in parts {
                match part {
                    crate::ast::FStringPart::Text(s) => children.push(RuntimeAstNode {
                        kind: AstNodeKind::String,
                        text: s.clone(),
                        ..default_node()
                    }),
                    crate::ast::FStringPart::Expr(e) => children.push(ast_from_expr_view(e)),
                    crate::ast::FStringPart::Formatted { expr, .. } => {
                        children.push(ast_from_expr_view(expr))
                    }
                }
            }
            RuntimeAstNode {
                kind: AstNodeKind::FString,
                children,
                ..default_node()
            }
        }
        ExprKind::Bool(b) => RuntimeAstNode {
            kind: AstNodeKind::Bool,
            bool_val: *b,
            ..default_node()
        },
        ExprKind::None => RuntimeAstNode {
            kind: AstNodeKind::NoneLit,
            ..default_node()
        },
        ExprKind::Var(name) => RuntimeAstNode {
            kind: AstNodeKind::VarRef,
            text: name.clone(),
            ..default_node()
        },
        ExprKind::Placeholder => RuntimeAstNode {
            kind: AstNodeKind::Placeholder,
            ..default_node()
        },
        ExprKind::Unary { op, operand } => RuntimeAstNode {
            kind: AstNodeKind::Unary,
            text: unary_op_text(*op).into(),
            slot_a: Some(Box::new(ast_from_expr_view(operand))),
            ..default_node()
        },
        ExprKind::Binary { op, left, right } => RuntimeAstNode {
            kind: AstNodeKind::Binary,
            text: binary_op_text(*op).into(),
            slot_a: Some(Box::new(ast_from_expr_view(left))),
            slot_b: Some(Box::new(ast_from_expr_view(right))),
            ..default_node()
        },
        ExprKind::Call { callee, args } => {
            let mut node = RuntimeAstNode {
                kind: AstNodeKind::FuncCall,
                slot_a: Some(Box::new(ast_from_expr_view(callee))),
                ..default_node()
            };
            node.call_args = args.iter().map(ast_from_call_arg).collect();
            node
        }
        ExprKind::MacroCall {
            name,
            tokens,
            is_raw,
        } => RuntimeAstNode {
            kind: AstNodeKind::MacroCall,
            text: name.clone(),
            bool_val: *is_raw,
            macro_tokens: tokens.clone(),
            ..default_node()
        },
        ExprKind::Member { object, field } => RuntimeAstNode {
            kind: AstNodeKind::MemberAccess,
            text: field.clone(),
            slot_a: Some(Box::new(ast_from_expr_view(object))),
            ..default_node()
        },
        ExprKind::Index { object, index } => RuntimeAstNode {
            kind: AstNodeKind::IndexAccess,
            slot_a: Some(Box::new(ast_from_expr_view(object))),
            slot_b: Some(Box::new(ast_from_expr_view(index))),
            ..default_node()
        },
        ExprKind::Slice {
            object,
            start,
            end,
            step,
        } => RuntimeAstNode {
            kind: AstNodeKind::Slice,
            slot_a: Some(Box::new(ast_from_expr_view(object))),
            slot_b: start.as_ref().map(|e| Box::new(ast_from_expr_view(e))),
            slot_c: end.as_ref().map(|e| Box::new(ast_from_expr_view(e))),
            children: step
                .as_ref()
                .map(|e| vec![ast_from_expr_view(e)])
                .unwrap_or_default(),
            ..default_node()
        },
        ExprKind::TypeConvert { type_expr, value } => RuntimeAstNode {
            kind: AstNodeKind::TypeConvert,
            slot_a: Some(Box::new(ast_from_expr_view(type_expr))),
            slot_b: Some(Box::new(ast_from_expr_view(value))),
            ..default_node()
        },
        ExprKind::List(elems) => RuntimeAstNode {
            kind: AstNodeKind::Vector,
            children: elems.iter().map(ast_from_expr_view).collect(),
            ..default_node()
        },
        ExprKind::Dict(entries) => {
            let mut node = RuntimeAstNode {
                kind: AstNodeKind::Dictionary,
                ..default_node()
            };
            for (k, v) in entries {
                node.children.push(RuntimeAstNode {
                    kind: AstNodeKind::DictEntry,
                    slot_a: Some(Box::new(ast_from_expr_view(k))),
                    slot_b: Some(Box::new(ast_from_expr_view(v))),
                    ..default_node()
                });
            }
            node
        }
        ExprKind::Quote {
            hygienic_names,
            placeholders,
            body,
        } => RuntimeAstNode {
            kind: AstNodeKind::QuoteExpr,
            hygienic_names: hygienic_names.clone(),
            binding_names: placeholders.clone(),
            bindings: Vec::new(),
            slot_a: Some(Box::new(ast_from_block_view(body))),
            ..default_node()
        },
        ExprKind::DoFunc { .. }
        | ExprKind::QuoteToken { .. }
        | ExprKind::Const(_)
        | ExprKind::Pipeline { .. }
        | ExprKind::ListComp { .. }
        | ExprKind::SetComp { .. }
        | ExprKind::DictComp { .. }
        | ExprKind::GeneratorExp { .. }
        | ExprKind::Match { .. }
        | ExprKind::IfThenElse { .. }
        | ExprKind::Handle { .. }
        | ExprKind::Go { .. }
        | ExprKind::ParFor { .. }
        | ExprKind::ParBlock { .. }
        | ExprKind::Snap { .. }
        | ExprKind::TryPropagate { .. }
        | ExprKind::Await { .. }
        | ExprKind::Suspend
        | ExprKind::Select { .. }
        | ExprKind::NamedAssign { .. }
        | ExprKind::Set(_)
        | ExprKind::Tuple(_)
        | ExprKind::Bytes(_) => RuntimeAstNode {
            kind: AstNodeKind::Expression,
            syntax: Some(Arc::new(AstSyntax::Expr(expr.clone()))),
            ..default_node()
        },
    }
}

fn ast_from_call_arg(arg: &CallArg) -> AstCallArg {
    AstCallArg {
        kw_name: arg.name.clone().unwrap_or_default(),
        is_splat: arg.is_splat,
        is_kwsplat: arg.is_kwsplat,
        value: ast_from_expr_view(&arg.value),
    }
}

#[must_use]
fn ast_from_block_view(block: &Block) -> RuntimeAstNode {
    RuntimeAstNode {
        kind: AstNodeKind::BlockStmt,
        stmts: block
            .iter()
            .filter(|ls| !matches!(ls.stmt, Stmt::Comment { .. }))
            .map(|ls| ast_from_stmt_view(&ls.stmt))
            .collect(),
        ..default_node()
    }
}

#[must_use]
fn ast_from_stmt_view(stmt: &Stmt) -> RuntimeAstNode {
    match stmt {
        Stmt::VarDecl {
            name,
            is_const,
            init,
            ..
        } => RuntimeAstNode {
            kind: AstNodeKind::VarDecl,
            text: name.clone(),
            bool_val: *is_const,
            slot_a: init.as_ref().map(|e| Box::new(ast_from_expr_view(e))),
            ..default_node()
        },
        Stmt::Assign { target, value } => {
            let mut node = RuntimeAstNode {
                kind: AstNodeKind::Assign,
                slot_a: Some(Box::new(ast_from_expr_view(value))),
                ..default_node()
            };
            if let LValue::Name(n) = target {
                node.text.clone_from(n);
            } else {
                node.slot_b = Some(Box::new(lvalue_to_ast(target)));
            }
            node
        }
        Stmt::Return(expr) => RuntimeAstNode {
            kind: AstNodeKind::ReturnStmt,
            slot_a: expr.as_ref().map(|e| Box::new(ast_from_expr_view(e))),
            ..default_node()
        },
        Stmt::If {
            cond,
            then_block,
            elifs,
            else_block,
        } => {
            let mut elif_stmts: Vec<RuntimeAstNode> = elifs
                .iter()
                .map(|(c, b)| RuntimeAstNode {
                    kind: AstNodeKind::IfStmt,
                    slot_a: Some(Box::new(ast_from_expr_view(c))),
                    slot_b: Some(Box::new(ast_from_block_view(b))),
                    ..default_node()
                })
                .collect();
            let mut node = RuntimeAstNode {
                kind: AstNodeKind::IfStmt,
                slot_a: Some(Box::new(ast_from_expr_view(cond))),
                slot_b: Some(Box::new(ast_from_block_view(then_block))),
                slot_c: else_block
                    .as_ref()
                    .map(|b| Box::new(ast_from_block_view(b))),
                ..default_node()
            };
            node.stmts = std::mem::take(&mut elif_stmts);
            node
        }
        Stmt::While { label, cond, body } => RuntimeAstNode {
            kind: AstNodeKind::WhileStmt,
            text: label.clone().unwrap_or_default(),
            slot_a: Some(Box::new(ast_from_expr_view(cond))),
            slot_b: Some(Box::new(ast_from_block_view(body))),
            ..default_node()
        },
        Stmt::For {
            label,
            items,
            body,
            else_block,
        } => RuntimeAstNode {
            kind: AstNodeKind::ForStmt,
            slot_a: items
                .first()
                .map(|i| Box::new(ast_from_expr_view(&i.iterable))),
            text: items.first().map(|i| i.name.clone()).unwrap_or_default(),
            binding_names: vec![
                label.clone().unwrap_or_default(),
                items
                    .first()
                    .and_then(|item| item.pattern.as_ref())
                    .map(crate::fmt::format_destruct)
                    .unwrap_or_default(),
            ],
            slot_b: Some(Box::new(ast_from_block_view(body))),
            slot_c: else_block
                .as_ref()
                .map(|block| Box::new(ast_from_block_view(block))),
            ..default_node()
        },
        Stmt::Loop { label, count, body } => RuntimeAstNode {
            kind: AstNodeKind::LoopStmt,
            text: label.clone().unwrap_or_default(),
            slot_a: count.as_ref().map(|e| Box::new(ast_from_expr_view(e))),
            slot_b: Some(Box::new(ast_from_block_view(body))),
            ..default_node()
        },
        Stmt::Break(label) => RuntimeAstNode {
            kind: AstNodeKind::BreakStmt,
            text: label.clone().unwrap_or_default(),
            ..default_node()
        },
        Stmt::Continue(label) => RuntimeAstNode {
            kind: AstNodeKind::ContinueStmt,
            text: label.clone().unwrap_or_default(),
            ..default_node()
        },
        Stmt::Throw(e) => RuntimeAstNode {
            kind: AstNodeKind::ThrowStmt,
            slot_a: Some(Box::new(ast_from_expr_view(e))),
            ..default_node()
        },
        Stmt::Match {
            subject,
            cases,
            else_block,
        } => {
            let mut node = RuntimeAstNode {
                kind: AstNodeKind::MatchStmt,
                slot_a: Some(Box::new(ast_from_expr_view(subject))),
                slot_c: else_block
                    .as_ref()
                    .map(|b| Box::new(ast_from_block_view(b))),
                ..default_node()
            };
            for case in cases {
                node.stmts.push(RuntimeAstNode {
                    kind: AstNodeKind::MatchCase,
                    slot_a: Some(Box::new(pattern_to_ast(&case.pattern))),
                    slot_b: Some(Box::new(ast_from_block_view(&case.body))),
                    ..default_node()
                });
            }
            node
        }
        Stmt::Try {
            body,
            catches,
            else_block,
        } => {
            let mut node = RuntimeAstNode {
                kind: AstNodeKind::TryStmt,
                slot_a: Some(Box::new(ast_from_block_view(body))),
                slot_c: else_block
                    .as_ref()
                    .map(|b| Box::new(ast_from_block_view(b))),
                ..default_node()
            };
            for catch in catches {
                let (name, type_name) = match &catch.pattern {
                    CatchPattern::Wildcard => (String::new(), None),
                    CatchPattern::Bind { name, type_name } => (name.clone(), type_name.clone()),
                };
                node.stmts.push(RuntimeAstNode {
                    kind: AstNodeKind::Unknown,
                    text: "Catch".into(),
                    hygienic_names: type_name.into_iter().collect(),
                    slot_a: if name.is_empty() {
                        None
                    } else {
                        Some(Box::new(RuntimeAstNode {
                            kind: AstNodeKind::VarRef,
                            text: name,
                            ..default_node()
                        }))
                    },
                    slot_b: Some(Box::new(ast_from_block_view(&catch.body))),
                    ..default_node()
                });
            }
            node
        }
        Stmt::Expr(e) => RuntimeAstNode {
            kind: AstNodeKind::ExprStmt,
            slot_a: Some(Box::new(ast_from_expr_view(e))),
            ..default_node()
        },
        Stmt::Block(b) => ast_from_block_view(b),
        _ => RuntimeAstNode {
            kind: AstNodeKind::Statement,
            syntax: Some(Arc::new(AstSyntax::Stmt(Box::new(stmt.clone())))),
            ..default_node()
        },
    }
}

fn lvalue_to_ast(lv: &LValue) -> RuntimeAstNode {
    match lv {
        LValue::Name(n) => RuntimeAstNode {
            kind: AstNodeKind::VarRef,
            text: n.clone(),
            ..default_node()
        },
        LValue::Member { object, field } => RuntimeAstNode {
            kind: AstNodeKind::MemberAccess,
            text: field.clone(),
            slot_a: Some(Box::new(ast_from_expr(object))),
            ..default_node()
        },
        LValue::Index { object, index } => RuntimeAstNode {
            kind: AstNodeKind::IndexAccess,
            slot_a: Some(Box::new(ast_from_expr(object))),
            slot_b: Some(Box::new(ast_from_expr(index))),
            ..default_node()
        },
        LValue::Slice {
            object,
            start,
            end,
            step,
        } => RuntimeAstNode {
            kind: AstNodeKind::Slice,
            slot_a: Some(Box::new(ast_from_expr(object))),
            slot_b: start.as_ref().map(|e| Box::new(ast_from_expr(e))),
            slot_c: end.as_ref().map(|e| Box::new(ast_from_expr(e))),
            children: step
                .as_ref()
                .map(|e| vec![ast_from_expr(e)])
                .unwrap_or_default(),
            ..default_node()
        },
    }
}

fn pattern_to_ast(pat: &Pattern) -> RuntimeAstNode {
    match pat {
        Pattern::Destruct(pattern) => RuntimeAstNode {
            kind: AstNodeKind::MatchPattern,
            text: "Destruct".into(),
            binding_names: vec![crate::fmt::format_destruct(pattern)],
            ..default_node()
        },
        Pattern::Bind(n) => RuntimeAstNode {
            kind: AstNodeKind::MatchPattern,
            text: "Bind".into(),
            binding_names: vec![n.clone()],
            ..default_node()
        },
        Pattern::Value(e) => RuntimeAstNode {
            kind: AstNodeKind::MatchPattern,
            text: "Expr".into(),
            slot_a: Some(Box::new(ast_from_expr(e))),
            ..default_node()
        },
        Pattern::List(elems) => {
            let mut node = RuntimeAstNode {
                kind: AstNodeKind::MatchPattern,
                text: "Vector".into(),
                ..default_node()
            };
            for el in elems {
                node.children.push(match el {
                    PatternElem::Bind(n) => RuntimeAstNode {
                        kind: AstNodeKind::MatchPattern,
                        text: "Bind".into(),
                        binding_names: vec![n.clone()],
                        ..default_node()
                    },
                    PatternElem::Nested(p) => pattern_to_ast(p),
                    PatternElem::Value(e) => RuntimeAstNode {
                        kind: AstNodeKind::MatchPattern,
                        text: "Expr".into(),
                        slot_a: Some(Box::new(ast_from_expr(e))),
                        ..default_node()
                    },
                });
            }
            node
        }
        Pattern::Tuple(elems) => {
            let mut node = RuntimeAstNode {
                kind: AstNodeKind::MatchPattern,
                text: "Tuple".into(),
                ..default_node()
            };
            for el in elems {
                node.children.push(match el {
                    PatternElem::Bind(n) => RuntimeAstNode {
                        kind: AstNodeKind::MatchPattern,
                        text: "Bind".into(),
                        binding_names: vec![n.clone()],
                        ..default_node()
                    },
                    PatternElem::Nested(p) => pattern_to_ast(p),
                    PatternElem::Value(e) => RuntimeAstNode {
                        kind: AstNodeKind::MatchPattern,
                        text: "Expr".into(),
                        slot_a: Some(Box::new(ast_from_expr(e))),
                        ..default_node()
                    },
                });
            }
            node
        }
        Pattern::Struct { type_name, fields } => RuntimeAstNode {
            kind: AstNodeKind::MatchPattern,
            text: "Struct".into(),
            hygienic_names: vec![type_name.clone()],
            binding_names: fields.clone(),
            ..default_node()
        },
        Pattern::Or(alts) => RuntimeAstNode {
            kind: AstNodeKind::MatchPattern,
            text: "Or".into(),
            children: alts.iter().map(pattern_to_ast).collect(),
            ..default_node()
        },
        Pattern::Call { type_name, args } => RuntimeAstNode {
            kind: AstNodeKind::MatchPattern,
            text: "Call".into(),
            hygienic_names: vec![type_name.clone()],
            children: args.iter().map(pattern_to_ast).collect(),
            ..default_node()
        },
    }
}

pub fn ast_to_source(node: &RuntimeAstNode) -> String {
    if node.kind == AstNodeKind::QuoteExpr {
        if let Some(body) = node.slot_a.as_deref() {
            if let Ok(body) = ast_to_block(body) {
                let expr = Expr::at(
                    node.line,
                    1,
                    ExprKind::Quote {
                        hygienic_names: node.hygienic_names.clone(),
                        placeholders: node.binding_names.clone(),
                        body,
                    },
                );
                return crate::fmt::format_expr(&expr);
            }
        }
    }
    if let Ok(expr) = ast_to_expr(node) {
        return crate::fmt::format_expr(&expr);
    }
    match ast_to_block(node) {
        Ok(stmts) => crate::fmt::format_program(&crate::ast::Program { stmts })
            .trim_end()
            .to_string(),
        Err(_) => format!("<ast:{:?}>", node.kind),
    }
}

pub(crate) fn ast_to_block(node: &RuntimeAstNode) -> Result<Block> {
    match node.syntax.as_deref() {
        Some(AstSyntax::Block(block)) => return Ok(block.clone()),
        Some(AstSyntax::Stmt(stmt)) => {
            return Ok(vec![LocatedStmt {
                line: node.line,
                column: 1,
                stmt: (**stmt).clone(),
            }])
        }
        Some(AstSyntax::Expr(expr)) => {
            return Ok(vec![LocatedStmt {
                line: expr.loc.line,
                column: expr.loc.column,
                stmt: Stmt::Expr(expr.clone()),
            }])
        }
        None => {}
    }
    match node.kind {
        AstNodeKind::BlockStmt => node
            .stmts
            .iter()
            .map(ast_to_stmt)
            .collect::<Result<Vec<_>>>()
            .map(|stmts| {
                stmts
                    .into_iter()
                    .map(|stmt| LocatedStmt {
                        line: 0,
                        column: 1,
                        stmt,
                    })
                    .collect()
            }),
        _ => Ok(vec![LocatedStmt {
            line: 0,
            column: 1,
            stmt: ast_to_stmt(node)?,
        }]),
    }
}

fn ast_to_stmt(node: &RuntimeAstNode) -> Result<Stmt> {
    match node.syntax.as_deref() {
        Some(AstSyntax::Stmt(stmt)) => return Ok((**stmt).clone()),
        Some(AstSyntax::Block(block)) => return Ok(Stmt::Block(block.clone())),
        Some(AstSyntax::Expr(expr)) => return Ok(Stmt::Expr(expr.clone())),
        None => {}
    }
    match node.kind {
        AstNodeKind::BlockStmt => Ok(Stmt::Block(
            node.stmts
                .iter()
                .map(ast_to_stmt)
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .map(|stmt| LocatedStmt {
                    line: 0,
                    column: 1,
                    stmt,
                })
                .collect(),
        )),
        AstNodeKind::VarDecl => Ok(Stmt::VarDecl {
            visibility: Visibility::Default,
            is_const: node.bool_val,
            is_var: true,
            name: node.text.clone(),
            type_expr: None,
            type_strong: false,
            init: node.slot_a.as_ref().map(|s| ast_to_expr(s)).transpose()?,
        }),
        AstNodeKind::Assign => {
            let target = if node.text.is_empty() {
                ast_to_lvalue(
                    node.slot_b
                        .as_deref()
                        .ok_or_else(|| RuntimeError::value_err("invalid assign AST"))?,
                )?
            } else {
                LValue::Name(node.text.clone())
            };
            Ok(Stmt::Assign {
                target,
                value: ast_to_expr(
                    node.slot_a
                        .as_deref()
                        .ok_or_else(|| RuntimeError::msg("assign missing value"))?,
                )?,
            })
        }
        AstNodeKind::ReturnStmt => Ok(Stmt::Return(
            node.slot_a.as_ref().map(|s| ast_to_expr(s)).transpose()?,
        )),
        AstNodeKind::IfStmt => {
            let mut elifs = Vec::new();
            for elif in &node.stmts {
                elifs.push((
                    ast_to_expr(
                        elif.slot_a
                            .as_deref()
                            .ok_or_else(|| RuntimeError::msg("elif missing cond"))?,
                    )?,
                    ast_to_block(
                        elif.slot_b
                            .as_deref()
                            .ok_or_else(|| RuntimeError::msg("elif missing body"))?,
                    )?,
                ));
            }
            Ok(Stmt::If {
                cond: ast_to_expr(
                    node.slot_a
                        .as_deref()
                        .ok_or_else(|| RuntimeError::msg("if missing cond"))?,
                )?,
                then_block: ast_to_block(
                    node.slot_b
                        .as_deref()
                        .ok_or_else(|| RuntimeError::msg("if missing body"))?,
                )?,
                elifs,
                else_block: node.slot_c.as_ref().map(|b| ast_to_block(b)).transpose()?,
            })
        }
        AstNodeKind::WhileStmt => Ok(Stmt::While {
            label: (!node.text.is_empty()).then(|| node.text.clone()),
            cond: ast_to_expr(
                node.slot_a
                    .as_deref()
                    .ok_or_else(|| RuntimeError::msg("while missing cond"))?,
            )?,
            body: ast_to_block(
                node.slot_b
                    .as_deref()
                    .ok_or_else(|| RuntimeError::msg("while missing body"))?,
            )?,
        }),
        AstNodeKind::ForStmt => Ok(Stmt::For {
            label: node
                .binding_names
                .first()
                .filter(|name| !name.is_empty())
                .cloned(),
            items: vec![ForItem {
                name: node.text.clone(),
                pattern: node
                    .binding_names
                    .get(1)
                    .filter(|source| !source.is_empty())
                    .map(|source| {
                        let program = Parser::parse(&format!("let {source} = none"))
                            .map_err(|error| RuntimeError::msg(error.to_string()))?;
                        match &program.stmts[0].stmt {
                            Stmt::DestructDecl { pattern, .. } => Ok(pattern.clone()),
                            _ => Err(RuntimeError::msg("invalid for destructuring AST")),
                        }
                    })
                    .transpose()?,
                iterable: ast_to_expr(
                    node.slot_a
                        .as_deref()
                        .ok_or_else(|| RuntimeError::msg("for missing iterable"))?,
                )?,
            }],
            body: ast_to_block(
                node.slot_b
                    .as_deref()
                    .ok_or_else(|| RuntimeError::msg("for missing body"))?,
            )?,
            else_block: node.slot_c.as_ref().map(|b| ast_to_block(b)).transpose()?,
        }),
        AstNodeKind::LoopStmt => Ok(Stmt::Loop {
            label: (!node.text.is_empty()).then(|| node.text.clone()),
            count: node.slot_a.as_ref().map(|s| ast_to_expr(s)).transpose()?,
            body: ast_to_block(
                node.slot_b
                    .as_deref()
                    .ok_or_else(|| RuntimeError::msg("loop missing body"))?,
            )?,
        }),
        AstNodeKind::BreakStmt => Ok(Stmt::Break(
            (!node.text.is_empty()).then(|| node.text.clone()),
        )),
        AstNodeKind::ContinueStmt => Ok(Stmt::Continue(
            (!node.text.is_empty()).then(|| node.text.clone()),
        )),
        AstNodeKind::ThrowStmt => Ok(Stmt::Throw(ast_to_expr(
            node.slot_a
                .as_deref()
                .ok_or_else(|| RuntimeError::msg("throw missing expr"))?,
        )?)),
        AstNodeKind::MatchStmt => {
            let mut cases = Vec::new();
            for case in &node.stmts {
                cases.push(MatchCase {
                    pattern: ast_to_pattern(
                        case.slot_a
                            .as_deref()
                            .ok_or_else(|| RuntimeError::msg("match case missing pattern"))?,
                    )?,
                    body: ast_to_block(
                        case.slot_b
                            .as_deref()
                            .ok_or_else(|| RuntimeError::msg("match case missing body"))?,
                    )?,
                });
            }
            Ok(Stmt::Match {
                subject: ast_to_expr(
                    node.slot_a
                        .as_deref()
                        .ok_or_else(|| RuntimeError::msg("match missing subject"))?,
                )?,
                cases,
                else_block: node.slot_c.as_ref().map(|b| ast_to_block(b)).transpose()?,
            })
        }
        AstNodeKind::TryStmt => {
            let mut catches = Vec::new();
            for catch in &node.stmts {
                if catch.text != "Catch" {
                    continue;
                }
                let pattern = if let Some(name_node) = catch.slot_a.as_deref() {
                    CatchPattern::Bind {
                        name: name_node.text.clone(),
                        type_name: catch.hygienic_names.first().cloned(),
                    }
                } else {
                    CatchPattern::Wildcard
                };
                catches.push(CatchClause {
                    pattern,
                    body: ast_to_block(
                        catch
                            .slot_b
                            .as_deref()
                            .ok_or_else(|| RuntimeError::msg("catch missing body"))?,
                    )?,
                });
            }
            Ok(Stmt::Try {
                body: ast_to_block(
                    node.slot_a
                        .as_deref()
                        .ok_or_else(|| RuntimeError::msg("try missing body"))?,
                )?,
                catches,
                else_block: node.slot_c.as_ref().map(|b| ast_to_block(b)).transpose()?,
            })
        }
        AstNodeKind::ExprStmt => Ok(Stmt::Expr(ast_to_expr(
            node.slot_a
                .as_deref()
                .ok_or_else(|| RuntimeError::msg("expr stmt missing expr"))?,
        )?)),
        _ => ast_to_expr(node).map(Stmt::Expr),
    }
}

fn ast_to_pattern(node: &RuntimeAstNode) -> Result<Pattern> {
    match node.text.as_str() {
        "Destruct" => {
            let source = node
                .binding_names
                .first()
                .ok_or_else(|| RuntimeError::msg("missing destructuring pattern AST"))?;
            let program = Parser::parse(&format!("let {source} = none"))
                .map_err(|error| RuntimeError::msg(error.to_string()))?;
            match &program.stmts[0].stmt {
                Stmt::DestructDecl { pattern, .. } => Ok(Pattern::Destruct(pattern.clone())),
                _ => Err(RuntimeError::msg("invalid destructuring pattern AST")),
            }
        }
        "Expr" => Ok(Pattern::Value(Box::new(ast_to_expr(
            node.slot_a
                .as_deref()
                .ok_or_else(|| RuntimeError::msg("pattern expr"))?,
        )?))),
        "Bind" => Ok(Pattern::Bind(
            node.binding_names.first().cloned().unwrap_or_default(),
        )),
        "Vector" => Ok(Pattern::List(
            node.children
                .iter()
                .map(|c| match c.text.as_str() {
                    "Bind" => Ok(PatternElem::Bind(
                        c.binding_names.first().cloned().unwrap_or_default(),
                    )),
                    "Expr" => Ok(PatternElem::Value(Box::new(ast_to_expr(
                        c.slot_a
                            .as_deref()
                            .ok_or_else(|| RuntimeError::msg("pattern"))?,
                    )?))),
                    _ => Ok(PatternElem::Nested(ast_to_pattern(c)?)),
                })
                .collect::<Result<_>>()?,
        )),
        "Tuple" => Ok(Pattern::Tuple(
            node.children
                .iter()
                .map(|c| match c.text.as_str() {
                    "Bind" => Ok(PatternElem::Bind(
                        c.binding_names.first().cloned().unwrap_or_default(),
                    )),
                    "Expr" => Ok(PatternElem::Value(Box::new(ast_to_expr(
                        c.slot_a
                            .as_deref()
                            .ok_or_else(|| RuntimeError::msg("pattern"))?,
                    )?))),
                    _ => Ok(PatternElem::Nested(ast_to_pattern(c)?)),
                })
                .collect::<Result<_>>()?,
        )),
        "Struct" => Ok(Pattern::Struct {
            type_name: node.hygienic_names.first().cloned().unwrap_or_default(),
            fields: node.binding_names.clone(),
        }),
        "Or" => Ok(Pattern::Or(
            node.children
                .iter()
                .map(ast_to_pattern)
                .collect::<Result<_>>()?,
        )),
        "Call" => Ok(Pattern::Call {
            type_name: node.hygienic_names.first().cloned().unwrap_or_default(),
            args: node
                .children
                .iter()
                .map(ast_to_pattern)
                .collect::<Result<_>>()?,
        }),
        _ => Err(RuntimeError::msg(format!(
            "unknown match pattern tag: {}",
            node.text
        ))),
    }
}

fn ast_to_lvalue(node: &RuntimeAstNode) -> Result<LValue> {
    match node.kind {
        AstNodeKind::VarRef => Ok(LValue::Name(node.text.clone())),
        AstNodeKind::MemberAccess => Ok(LValue::Member {
            object: Box::new(ast_to_expr(
                node.slot_a
                    .as_deref()
                    .ok_or_else(|| RuntimeError::msg("member lvalue"))?,
            )?),
            field: node.text.clone(),
        }),
        AstNodeKind::IndexAccess => Ok(LValue::Index {
            object: Box::new(ast_to_expr(
                node.slot_a
                    .as_deref()
                    .ok_or_else(|| RuntimeError::msg("index lvalue"))?,
            )?),
            index: Box::new(ast_to_expr(
                node.slot_b
                    .as_deref()
                    .ok_or_else(|| RuntimeError::msg("index lvalue"))?,
            )?),
        }),
        _ => Err(RuntimeError::value_err("invalid lvalue AST")),
    }
}

pub(crate) fn ast_to_expr(node: &RuntimeAstNode) -> Result<Expr> {
    if let Some(AstSyntax::Expr(expr)) = node.syntax.as_deref() {
        return Ok(expr.clone());
    }
    match node.kind {
        AstNodeKind::Number => Ok(Expr::at(
            node.line.max(1),
            1,
            ExprKind::Number(node.text.clone()),
        )),
        AstNodeKind::String => Ok(Expr::at(
            node.line.max(1),
            1,
            ExprKind::String(node.text.clone()),
        )),
        AstNodeKind::FString => {
            let mut parts = Vec::new();
            for child in &node.children {
                if child.kind == AstNodeKind::String {
                    parts.push(crate::ast::FStringPart::Text(child.text.clone()));
                } else {
                    parts.push(crate::ast::FStringPart::Expr(Box::new(ast_to_expr(child)?)));
                }
            }
            Ok(Expr::at(node.line.max(1), 1, ExprKind::FString(parts)))
        }
        AstNodeKind::Bool => Ok(Expr::at(node.line.max(1), 1, ExprKind::Bool(node.bool_val))),
        AstNodeKind::NoneLit => Ok(Expr::at(node.line.max(1), 1, ExprKind::None)),
        AstNodeKind::VarRef => Ok(Expr::at(
            node.line.max(1),
            1,
            ExprKind::Var(node.text.clone()),
        )),
        AstNodeKind::Placeholder => Ok(Expr::at(node.line.max(1), 1, ExprKind::Placeholder)),
        AstNodeKind::Unary => Ok(Expr::at(
            node.line.max(1),
            1,
            ExprKind::Unary {
                op: parse_unary_op(&node.text)?,
                operand: Box::new(ast_to_expr(
                    node.slot_a
                        .as_deref()
                        .ok_or_else(|| RuntimeError::msg("unary missing operand"))?,
                )?),
            },
        )),
        AstNodeKind::Binary => Ok(Expr::at(
            node.line.max(1),
            1,
            ExprKind::Binary {
                op: parse_binary_op(&node.text)?,
                left: Box::new(ast_to_expr(
                    node.slot_a
                        .as_deref()
                        .ok_or_else(|| RuntimeError::msg("binary missing left"))?,
                )?),
                right: Box::new(ast_to_expr(
                    node.slot_b
                        .as_deref()
                        .ok_or_else(|| RuntimeError::msg("binary missing right"))?,
                )?),
            },
        )),
        AstNodeKind::FuncCall => Ok(Expr::at(
            node.line.max(1),
            1,
            ExprKind::Call {
                callee: Box::new(ast_to_expr(
                    node.slot_a
                        .as_deref()
                        .ok_or_else(|| RuntimeError::msg("call missing callee"))?,
                )?),
                args: node
                    .call_args
                    .iter()
                    .map(ast_to_call_arg)
                    .collect::<Result<_>>()?,
            },
        )),
        AstNodeKind::MacroCall => Ok(Expr::at(
            node.line.max(1),
            1,
            ExprKind::MacroCall {
                name: node.text.clone(),
                tokens: node.macro_tokens.clone(),
                is_raw: node.bool_val,
            },
        )),
        AstNodeKind::MemberAccess => Ok(Expr::at(
            node.line.max(1),
            1,
            ExprKind::Member {
                object: Box::new(ast_to_expr(
                    node.slot_a
                        .as_deref()
                        .ok_or_else(|| RuntimeError::msg("member missing object"))?,
                )?),
                field: node.text.clone(),
            },
        )),
        AstNodeKind::IndexAccess => Ok(Expr::at(
            node.line.max(1),
            1,
            ExprKind::Index {
                object: Box::new(ast_to_expr(
                    node.slot_a
                        .as_deref()
                        .ok_or_else(|| RuntimeError::msg("index missing object"))?,
                )?),
                index: Box::new(ast_to_expr(
                    node.slot_b
                        .as_deref()
                        .ok_or_else(|| RuntimeError::msg("index missing index"))?,
                )?),
            },
        )),
        AstNodeKind::TypeConvert => Ok(Expr::at(
            node.line.max(1),
            1,
            ExprKind::TypeConvert {
                type_expr: Box::new(ast_to_expr(
                    node.slot_a
                        .as_deref()
                        .ok_or_else(|| RuntimeError::msg("type convert missing type"))?,
                )?),
                value: Box::new(ast_to_expr(
                    node.slot_b
                        .as_deref()
                        .ok_or_else(|| RuntimeError::msg("type convert missing value"))?,
                )?),
            },
        )),
        AstNodeKind::Vector => Ok(Expr::at(
            node.line.max(1),
            1,
            ExprKind::List(
                node.children
                    .iter()
                    .map(ast_to_expr)
                    .collect::<Result<_>>()?,
            ),
        )),
        AstNodeKind::BlockStmt => {
            let stmts = ast_to_block(node)?;
            if stmts.len() == 1 {
                if let Stmt::Expr(e) = &stmts[0].stmt {
                    return Ok(e.clone());
                }
            }
            Err(RuntimeError::msg("block used as expression in eval"))
        }
        AstNodeKind::QuoteExpr => Ok(Expr::at(
            node.line.max(1),
            1,
            ExprKind::Quote {
                hygienic_names: node.hygienic_names.clone(),
                placeholders: node.binding_names.clone(),
                body: ast_to_block(
                    node.slot_a
                        .as_deref()
                        .ok_or_else(|| RuntimeError::msg("quote missing body"))?,
                )?,
            },
        )),
        _ => Err(RuntimeError::msg(format!(
            "cannot convert AST kind {:?} to expression",
            node.kind
        ))),
    }
}

fn ast_to_call_arg(arg: &AstCallArg) -> Result<CallArg> {
    Ok(CallArg {
        name: if arg.kw_name.is_empty() {
            None
        } else {
            Some(arg.kw_name.clone())
        },
        is_splat: arg.is_splat,
        is_kwsplat: arg.is_kwsplat,
        value: ast_to_expr(&arg.value)?,
    })
}
