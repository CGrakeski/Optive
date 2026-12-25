//! 不可达代码检查：语句与块是否必然离开当前控制流。

use crate::ast::{Block, Stmt};

use super::Diagnostic;

pub(super) fn unreachable_in_block(stmts: &Block, diags: &mut Vec<Diagnostic>) {
    let mut dead = false;
    for st in stmts {
        if matches!(&st.stmt, Stmt::Comment { .. }) {
            continue;
        }
        if dead {
            diags.push((st.line, st.column, "unreachable code".into()));
            continue;
        }
        match &st.stmt {
            Stmt::Return(_) | Stmt::Throw(_) | Stmt::Break(_) | Stmt::Continue(_) => dead = true,
            Stmt::If {
                then_block,
                elifs,
                else_block,
                ..
            } => {
                unreachable_in_block(then_block, diags);
                for (_, b) in elifs {
                    unreachable_in_block(b, diags);
                }
                if let Some(b) = else_block {
                    unreachable_in_block(b, diags);
                }
            }
            Stmt::While { body, .. } | Stmt::Loop { body, .. } => {
                unreachable_in_block(body, diags);
            }
            Stmt::For {
                body, else_block, ..
            } => {
                unreachable_in_block(body, diags);
                if let Some(else_block) = else_block {
                    unreachable_in_block(else_block, diags);
                }
            }
            Stmt::FuncDecl { body, .. } | Stmt::MacroDecl { body, .. } => {
                unreachable_in_block(body, diags);
            }
            Stmt::FriendFuncDecl { body: Some(b), .. } => {
                unreachable_in_block(b, diags);
            }
            Stmt::Try {
                body,
                catches,
                else_block,
            } => {
                unreachable_in_block(body, diags);
                for c in catches {
                    unreachable_in_block(&c.body, diags);
                }
                if let Some(b) = else_block {
                    unreachable_in_block(b, diags);
                }
            }
            Stmt::Match {
                cases, else_block, ..
            } => {
                for c in cases {
                    unreachable_in_block(&c.body, diags);
                }
                if let Some(b) = else_block {
                    unreachable_in_block(b, diags);
                }
            }
            Stmt::With { body, .. } | Stmt::Block(body) => unreachable_in_block(body, diags),
            Stmt::StructDecl { methods, .. } => {
                for m in methods {
                    unreachable_in_block(&m.body, diags);
                }
            }
            Stmt::EnumDecl { methods, .. } => {
                for m in methods {
                    unreachable_in_block(&m.body, diags);
                }
            }
            _ => {}
        }
        if stmt_definitely_exits(&st.stmt) {
            dead = true;
        }
    }
}

pub(super) fn stmt_definitely_exits(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Return(_) | Stmt::Throw(_) | Stmt::Break(_) | Stmt::Continue(_) => true,
        Stmt::Block(body) => block_definitely_exits(body),
        Stmt::If {
            then_block,
            elifs,
            else_block: Some(else_block),
            ..
        } => {
            block_definitely_exits(then_block)
                && elifs.iter().all(|(_, body)| block_definitely_exits(body))
                && block_definitely_exits(else_block)
        }
        Stmt::Match {
            cases,
            else_block: Some(else_block),
            ..
        } => {
            !cases.is_empty()
                && cases.iter().all(|case| block_definitely_exits(&case.body))
                && block_definitely_exits(else_block)
        }
        _ => false,
    }
}

fn block_definitely_exits(body: &Block) -> bool {
    body.iter()
        .rev()
        .find(|located| !matches!(located.stmt, Stmt::Comment { .. }))
        .is_some_and(|located| stmt_definitely_exits(&located.stmt))
}
