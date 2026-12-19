//! 宏 / quote / eval 用的运行时 AST 值。

use std::collections::HashMap;

use crate::ast::{
    BinaryOp, Block, CallArg, CatchClause, CatchPattern, Expr, ExprKind, ForItem, LValue,
    LocatedStmt, MatchCase, Pattern, PatternElem, Stmt, UnaryOp, Visibility,
};
use crate::error::RuntimeError;
use crate::frontend::token::Token;
use crate::parser::Parser;
use crate::shared::Shared;
use crate::value::{FieldTypeInfo, Num, StructDef, StructInstance, Value};
use crate::vm::Vm;
use crate::Result;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AstNodeKind {
    Unknown,
    /// 绑定捕获的单个 token。
    TokenValue,
    Expression,
    Statement,
    Number,
    String,
    FString,
    Bool,
    NoneLit,
    /// 绑定绑定到运行时值（可能为共享 Cell，保持与创建作用域的活性连接）。
    LiveValue,
    VarRef,
    Placeholder,
    Unary,
    Binary,
    FuncCall,
    MacroCall,
    MemberAccess,
    TypeConvert,
    IndexAccess,
    Slice,
    Vector,
    Dictionary,
    DictEntry,
    QuoteExpr,
    BlockStmt,
    VarDecl,
    Assign,
    ReturnStmt,
    IfStmt,
    WhileStmt,
    ForStmt,
    LoopStmt,
    BreakStmt,
    ContinueStmt,
    ThrowStmt,
    TryStmt,
    MatchStmt,
    MatchCase,
    MatchPattern,
    ExprStmt,
    /// 包装：捕获的 `Value::RuntimeAst` 绑定（宏参数），与计算得到的字面量区分。
    FrozenAst,
}

impl AstNodeKind {
    #[must_use]
    pub const fn struct_name(self) -> Option<&'static str> {
        match self {
            Self::Number => Some("AstNumber"),
            Self::String => Some("AstString"),
            Self::FString => Some("AstFString"),
            Self::Bool => Some("AstBool"),
            Self::VarRef => Some("AstVarRef"),
            Self::Unary => Some("AstUnary"),
            Self::Binary => Some("AstBinary"),
            Self::FuncCall => Some("AstFuncCall"),
            Self::MacroCall => Some("AstMacroCall"),
            Self::MemberAccess => Some("AstMemberAccess"),
            Self::TypeConvert => Some("AstTypeConvert"),
            Self::IndexAccess => Some("AstIndexAccess"),
            Self::Vector => Some("AstVector"),
            Self::QuoteExpr => Some("AstQuote"),
            _ => None,
        }
    }
}

/// 将宏参数 `::` 注解名（如 `VarRefNode`）映射为节点种类。
#[must_use]
pub fn annotation_to_kind(name: &str) -> Option<AstNodeKind> {
    match name {
        "VarRefNode" | "AstVarRef" => Some(AstNodeKind::VarRef),
        "NumberNode" | "AstNumber" => Some(AstNodeKind::Number),
        "StringNode" | "AstString" => Some(AstNodeKind::String),
        "FStringNode" | "AstFString" => Some(AstNodeKind::FString),
        "BoolNode" | "AstBool" => Some(AstNodeKind::Bool),
        "UnaryNode" | "AstUnary" => Some(AstNodeKind::Unary),
        "BinaryNode" | "AstBinary" => Some(AstNodeKind::Binary),
        "FuncCallExprNode" | "AstFuncCall" => Some(AstNodeKind::FuncCall),
        "MacroCallExprNode" | "AstMacroCall" => Some(AstNodeKind::MacroCall),
        "MemberAccessNode" | "AstMemberAccess" => Some(AstNodeKind::MemberAccess),
        "TypeConvertExprNode" | "AstTypeConvert" => Some(AstNodeKind::TypeConvert),
        "IndexAccessNode" | "AstIndexAccess" => Some(AstNodeKind::IndexAccess),
        "VectorNode" | "AstVector" => Some(AstNodeKind::Vector),
        "QuoteExprNode" | "AstQuote" => Some(AstNodeKind::QuoteExpr),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct AstCallArg {
    pub is_kwsplat: bool,
    pub kw_name: String,
    pub is_splat: bool,
    pub value: RuntimeAstNode,
}

/// Canonical syntax is retained intact; reflection fields are an adapter,
/// never a reduced execution language.
#[derive(Debug, Clone)]
pub enum AstSyntax {
    Expr(Expr),
    Stmt(Box<Stmt>),
    Block(Block),
}

#[derive(Debug, Clone)]
pub struct RuntimeAstNode {
    pub syntax: Option<Arc<AstSyntax>>,
    pub kind: AstNodeKind,
    pub line: usize,
    pub text: String,
    pub bool_val: bool,
    pub stmts: Vec<Self>,
    pub children: Vec<Self>,
    pub slot_a: Option<Box<Self>>,
    pub slot_b: Option<Box<Self>>,
    pub slot_c: Option<Box<Self>>,
    pub hygienic_names: Vec<String>,
    pub binding_names: Vec<String>,
    pub bindings: Vec<Self>,
    pub call_args: Vec<AstCallArg>,
    /// `name{...}` 调用点固化的 token 串。
    pub macro_tokens: Vec<Token>,
    /// 绑定携带的运行时值（如 `LiveValue` 的共享 Cell）。
    pub const_value: Option<Value>,
}

impl RuntimeAstNode {
    /// Apply syntax transformations to the canonical AST, then refresh the
    /// reflection view. Assignment targets and binding patterns use the same
    /// visitor as variable references.
    pub(crate) fn visit_syntax_mut<V: crate::frontend::visit::VisitMut + ?Sized>(
        &mut self,
        visitor: &mut V,
    ) {
        if self.kind == AstNodeKind::QuoteExpr && self.syntax.is_none() {
            if let Some(body) = &mut self.slot_a {
                body.visit_syntax_mut(visitor);
            }
            return;
        }
        let syntax = self.syntax.as_deref().cloned().or_else(|| {
            ast_to_expr(self)
                .map(AstSyntax::Expr)
                .or_else(|_| ast_to_block(self).map(AstSyntax::Block))
                .ok()
        });
        if let Some(mut syntax) = syntax {
            match &mut syntax {
                AstSyntax::Expr(expr) => visitor.expr(expr),
                AstSyntax::Stmt(stmt) => visitor.stmt(stmt),
                AstSyntax::Block(body) => crate::frontend::visit::block(visitor, body),
            }
            *self = match &syntax {
                AstSyntax::Expr(expr) => ast_from_expr(expr),
                AstSyntax::Stmt(stmt) => ast_from_stmt(stmt),
                AstSyntax::Block(body) => ast_from_block(body),
            };
        }
    }

    /// 消耗节点，装箱为运行时 `Value::RuntimeAst`。
    #[must_use]
    pub fn to_value(self) -> Value {
        Value::RuntimeAst(Arc::new(self))
    }

    /// 兼容旧名。
    #[must_use]
    #[inline]
    pub fn into_value(self) -> Value {
        self.to_value()
    }
}

#[must_use]
pub const fn value_is_ast(v: &Value) -> bool {
    matches!(v, Value::RuntimeAst(_))
}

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

const fn default_node() -> RuntimeAstNode {
    RuntimeAstNode {
        syntax: None,
        kind: AstNodeKind::Unknown,
        line: 0,
        text: String::new(),
        bool_val: false,
        stmts: Vec::new(),
        children: Vec::new(),
        slot_a: None,
        slot_b: None,
        slot_c: None,
        hygienic_names: Vec::new(),
        binding_names: Vec::new(),
        bindings: Vec::new(),
        call_args: Vec::new(),
        macro_tokens: Vec::new(),
        const_value: None,
    }
}

const fn unary_op_text(op: UnaryOp) -> &'static str {
    match op {
        UnaryOp::Neg => "-",
        UnaryOp::Not => "not",
        UnaryOp::TruthyNot => "!",
        UnaryOp::Invert => "~",
    }
}

const fn binary_op_text(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Add => "+",
        BinaryOp::Sub => "-",
        BinaryOp::Mul => "*",
        BinaryOp::Div => "/",
        BinaryOp::Mod => "%",
        BinaryOp::Pow => "**",
        BinaryOp::BitAnd => "&",
        BinaryOp::BitOr => "|",
        BinaryOp::BitXor => "^",
        BinaryOp::LShift => "<<",
        BinaryOp::RShift => ">>",
        BinaryOp::Eq => "==",
        BinaryOp::Ne => "!=",
        BinaryOp::Lt => "<",
        BinaryOp::Le => "<=",
        BinaryOp::Gt => ">",
        BinaryOp::Ge => ">=",
        BinaryOp::In => "in",
        BinaryOp::Is => "is",
        BinaryOp::IsNot => "is not",
        BinaryOp::And => "and",
        BinaryOp::Or => "or",
    }
}

#[must_use]
/// quote 产物：卫生名重命名后的模板（占位符未绑定时保持普通标识符）。
pub fn quote_ast(
    hygienic_names: Vec<String>,
    placeholder_names: Vec<String>,
    mut body: RuntimeAstNode,
) -> RuntimeAstNode {
    static NEXT_QUOTE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let quote_id = NEXT_QUOTE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut rename_map = HashMap::new();
    for name in &hygienic_names {
        rename_map.insert(name.clone(), format!("__q_{quote_id}_{name}"));
    }
    rename_in_node(&mut body, &rename_map);

    RuntimeAstNode {
        kind: AstNodeKind::QuoteExpr,
        hygienic_names,
        binding_names: placeholder_names,
        bindings: Vec::new(),
        slot_a: Some(Box::new(body)),
        ..default_node()
    }
}

/// bind 的绑定源：表达式，或语句块（用于语句位置的整体替换）。
#[derive(Debug, Clone)]
pub enum BindSource {
    Expr(Expr),
    Stmts(Block),
}

/// §3.4 值 → AST 转换规则。
pub fn bind_value_to_source(value: &Value) -> Result<BindSource> {
    match value {
        Value::RuntimeAst(node) => {
            if let Some(AstSyntax::Block(block)) = node.syntax.as_deref() {
                // 单表达式块退化为表达式绑定，允许出现在表达式位置。
                if block.len() == 1 {
                    if let crate::ast::Stmt::Expr(e) = &block[0].stmt {
                        return Ok(BindSource::Expr(e.clone()));
                    }
                }
                return Ok(BindSource::Stmts(block.clone()));
            }
            if let Some(AstSyntax::Stmt(stmt)) = node.syntax.as_deref() {
                return Ok(BindSource::Stmts(vec![LocatedStmt {
                    line: node.line.max(1),
                    column: 1,
                    stmt: (**stmt).clone(),
                }]));
            }
            Ok(BindSource::Expr(ast_to_expr(node)?))
        }
        Value::List(items) => {
            let all_tokens = items.borrow().iter().all(|v| matches!(v, Value::Token(_)));
            if all_tokens {
                let tokens: Vec<Token> = items
                    .borrow()
                    .iter()
                    .map(|v| match v {
                        Value::Token(t) => (**t).clone(),
                        _ => unreachable!(),
                    })
                    .collect();
                let program = crate::parser::Parser::parse_tokens(tokens)
                    .map_err(|e| RuntimeError::msg(format!("std.tokens.parse: {e}")))?;
                return Ok(BindSource::Stmts(program.stmts));
            }
            // list 常量节点：codegen 时按常量求值，不产生构造代码。
            Ok(BindSource::Expr(Expr::at(
                1,
                1,
                ExprKind::Const(Arc::new(value.clone())),
            )))
        }
        Value::Num(n) => Ok(BindSource::Expr(Expr::at(
            1,
            1,
            ExprKind::Number(n.to_string()),
        ))),
        Value::Text(s) => Ok(BindSource::Expr(Expr::at(
            1,
            1,
            ExprKind::String(s.clone()),
        ))),
        Value::Bool(b) => Ok(BindSource::Expr(Expr::at(1, 1, ExprKind::Bool(*b)))),
        Value::None => Ok(BindSource::Expr(Expr::at(1, 1, ExprKind::None))),
        // dict / set / struct / variant / tuple 等一律常量节点。
        _ => Ok(BindSource::Expr(Expr::at(
            1,
            1,
            ExprKind::Const(Arc::new(value.clone())),
        ))),
    }
}

struct BindSubst<'a> {
    binds: &'a HashMap<String, BindSource>,
    error: Option<RuntimeError>,
}

impl crate::frontend::visit::VisitMut for BindSubst<'_> {
    fn expr(&mut self, expr: &mut Expr) {
        if self.error.is_some() {
            return;
        }
        if let ExprKind::Var(name) = &expr.kind {
            if let Some(source) = self.binds.get(name) {
                match source {
                    BindSource::Expr(e) => {
                        *expr = e.clone();
                    }
                    BindSource::Stmts(_) => {
                        self.error = Some(RuntimeError::msg("宏展开结果种类与该位置不匹配"));
                    }
                }
                return;
            }
        }
        // 不进入嵌套 quote / quote_token 体：其占位符属于内层模板。
        if matches!(
            expr.kind,
            ExprKind::Quote { .. } | ExprKind::QuoteToken { .. }
        ) {
            return;
        }
        crate::frontend::visit::walk_expr(self, expr);
    }

    fn stmt(&mut self, stmt: &mut Stmt) {
        if self.error.is_some() {
            return;
        }
        if let Stmt::Expr(e) = stmt {
            if let ExprKind::Var(name) = &e.kind {
                if let Some(BindSource::Stmts(b)) = self.binds.get(name) {
                    *stmt = Stmt::Block(b.clone());
                    return;
                }
            }
        }
        crate::frontend::visit::walk_stmt(self, stmt);
    }
}

/// `.bind(...)`：在 quote 产物上替换占位符；后一次 bind 覆盖同名占位符。
/// 产物与原产物同类型（块 AST）。
pub fn bind_quote_node(node: &RuntimeAstNode, binds: &[(String, Value)]) -> Result<RuntimeAstNode> {
    // QuoteExpr：未绑定的 quote 产物；其他形态：仅当携带 binding_names 时
    // 接受（bind 的产物，支持链式 `.bind`），否则拒绝。
    if node.kind != AstNodeKind::QuoteExpr && node.binding_names.is_empty() {
        return Err(RuntimeError::type_err(".bind 只能作用于 quote 产物"));
    }
    // QuoteExpr：体在 slot_a；bind 产物（BlockStmt 形态）：体就是节点本身
    //（syntax 缓存里有原始 Block）。
    let mut body = if node.kind == AstNodeKind::QuoteExpr {
        let body_node = node
            .slot_a
            .as_deref()
            .ok_or_else(|| RuntimeError::msg("empty quote AST"))?;
        ast_to_block(body_node)?
    } else {
        ast_to_block(node)?
    };

    let mut map: HashMap<String, BindSource> = HashMap::new();
    for (name, value) in binds {
        if !node.binding_names.contains(name) {
            return Err(RuntimeError::msg(format!(
                ".bind 的占位符 {name} 未在 with 中声明"
            )));
        }
        let source = bind_value_to_source(value)?;
        map.insert(name.clone(), source);
    }
    let mut subst = BindSubst {
        binds: &map,
        error: None,
    };
    crate::frontend::visit::block(&mut subst, &mut body);
    if let Some(err) = subst.error {
        return Err(err);
    }
    // 产物保持 Block 形态（ast_to_* 反向转换与 const 展开器依赖它），
    // 但携带 binding_names：使链式 `.bind` 能在此产物上继续工作。
    let mut out = ast_from_block(&body);
    out.binding_names = node.binding_names.clone();
    Ok(out)
}

fn rename_in_node(node: &mut RuntimeAstNode, rename_map: &HashMap<String, String>) {
    struct Rename<'a>(&'a HashMap<String, String>);
    impl crate::frontend::visit::VisitMut for Rename<'_> {
        fn identifier(&mut self, name: &mut String) {
            if let Some(replacement) = self.0.get(name) {
                name.clone_from(replacement);
            }
        }
    }
    node.visit_syntax_mut(&mut Rename(rename_map));
}

pub fn binding_var_name_for_quote(expr: &RuntimeAstNode) -> Result<String> {
    if expr.kind == AstNodeKind::VarRef {
        Ok(expr.text.clone())
    } else {
        Err(RuntimeError::type_err(
            "quote binding must be a simple identifier",
        ))
    }
}

pub fn capture_quote_binding_value(vm: &Vm, expr: &RuntimeAstNode) -> Result<Value> {
    let name = binding_var_name_for_quote(expr)?;
    vm.load_name(&name)
}

pub fn value_to_quote_binding_ast(value: &Value) -> Result<RuntimeAstNode> {
    match value {
        Value::RuntimeAst(n) => Ok(RuntimeAstNode {
            kind: AstNodeKind::FrozenAst,
            slot_a: Some(Box::new((**n).clone())),
            ..default_node()
        }),
        Value::Num(n) => Ok(RuntimeAstNode {
            kind: AstNodeKind::Number,
            text: n.to_string(),
            ..default_node()
        }),
        Value::Text(s) => Ok(RuntimeAstNode {
            kind: AstNodeKind::String,
            text: s.clone(),
            ..default_node()
        }),
        Value::Bool(b) => Ok(RuntimeAstNode {
            kind: AstNodeKind::Bool,
            bool_val: *b,
            ..default_node()
        }),
        Value::List(items) => {
            let children: Vec<RuntimeAstNode> = items
                .borrow()
                .iter()
                .map(value_to_quote_binding_ast)
                .collect::<Result<_>>()?;
            Ok(RuntimeAstNode {
                kind: AstNodeKind::Vector,
                children,
                ..default_node()
            })
        }
        Value::Cell(c) => Ok(RuntimeAstNode {
            kind: AstNodeKind::LiveValue,
            const_value: Some(Value::Cell(c.clone())),
            ..default_node()
        }),
        Value::Token(t) => Ok(RuntimeAstNode {
            kind: AstNodeKind::TokenValue,
            macro_tokens: vec![(**t).clone()],
            ..default_node()
        }),
        other => Err(RuntimeError::type_err(format!(
            "quote binding value must be AST or literal, got {}",
            other.type_name()
        ))),
    }
}

/// 展开时将 quote AST 中烘焙的 `with` 绑定还原为运行时值。
pub fn quote_binding_to_value(node: &RuntimeAstNode) -> Result<Value> {
    match node.kind {
        AstNodeKind::Number => Ok(Value::Num(Num::from_literal(&node.text)?)),
        AstNodeKind::String => Ok(Value::Text(node.text.clone())),
        AstNodeKind::Bool => Ok(Value::Bool(node.bool_val)),
        AstNodeKind::NoneLit => Ok(Value::None),
        AstNodeKind::FrozenAst => {
            let inner = node
                .slot_a
                .as_ref()
                .ok_or_else(|| RuntimeError::msg("FrozenAst binding missing payload"))?;
            Ok(Value::RuntimeAst(Arc::new((**inner).clone())))
        }
        AstNodeKind::LiveValue => node
            .const_value
            .clone()
            .ok_or_else(|| RuntimeError::msg("live binding missing payload")),
        AstNodeKind::TokenValue => {
            let t = node
                .macro_tokens
                .first()
                .ok_or_else(|| RuntimeError::msg("token binding missing payload"))?;
            Ok(Value::Token(Arc::new(t.clone())))
        }
        AstNodeKind::Vector => {
            let items: Vec<Value> = node
                .children
                .iter()
                .map(quote_binding_to_value)
                .collect::<Result<_>>()?;
            Ok(Value::List(Shared::new(items)))
        }
        _ => Ok(node.clone().into_value()),
    }
}

/// 深度优先遍历 AST 节点树；对每个节点调用 `visit`。
pub fn walk_ast_nodes(
    node: &RuntimeAstNode,
    visit: &mut dyn FnMut(&RuntimeAstNode) -> Result<()>,
) -> Result<()> {
    if let Some(syntax) = node.syntax.as_deref() {
        struct Walk<'a> {
            visit: &'a mut dyn FnMut(&RuntimeAstNode) -> Result<()>,
            error: Option<RuntimeError>,
        }
        impl crate::frontend::visit::VisitMut for Walk<'_> {
            fn expr(&mut self, expr: &mut Expr) {
                if self.error.is_some() {
                    return;
                }
                self.error = (self.visit)(&ast_from_expr(expr)).err();
                if self.error.is_none() {
                    crate::frontend::visit::walk_expr(self, expr);
                }
            }
            fn stmt(&mut self, stmt: &mut Stmt) {
                if self.error.is_some() {
                    return;
                }
                self.error = (self.visit)(&ast_from_stmt(stmt)).err();
                if self.error.is_none() {
                    crate::frontend::visit::walk_stmt(self, stmt);
                }
            }
        }
        let mut walk = Walk { visit, error: None };
        match syntax.clone() {
            AstSyntax::Expr(mut expr) => {
                crate::frontend::visit::VisitMut::expr(&mut walk, &mut expr)
            }
            AstSyntax::Stmt(mut stmt) => {
                crate::frontend::visit::VisitMut::stmt(&mut walk, &mut stmt)
            }
            AstSyntax::Block(mut body) => {
                (walk.visit)(node)?;
                crate::frontend::visit::block(&mut walk, &mut body);
            }
        }
        return walk.error.map_or(Ok(()), Err);
    }
    visit(node)?;
    for child in &node.children {
        walk_ast_nodes(child, visit)?;
    }
    for arg in &node.call_args {
        walk_ast_nodes(&arg.value, visit)?;
    }
    for stmt in &node.stmts {
        walk_ast_nodes(stmt, visit)?;
    }
    for binding in &node.bindings {
        walk_ast_nodes(binding, visit)?;
    }
    if let Some(a) = node.slot_a.as_deref() {
        walk_ast_nodes(a, visit)?;
    }
    if let Some(b) = node.slot_b.as_deref() {
        walk_ast_nodes(b, visit)?;
    }
    if let Some(c) = node.slot_c.as_deref() {
        walk_ast_nodes(c, visit)?;
    }
    Ok(())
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

pub fn eval_ast_value(vm: &mut Vm, node: &RuntimeAstNode) -> Result<Value> {
    let body = if node.kind == AstNodeKind::QuoteExpr {
        node.slot_a
            .as_deref()
            .ok_or_else(|| RuntimeError::msg("empty quote AST"))?
    } else {
        node
    };

    let block = ast_to_block(body)?;
    let mut bindings = HashMap::new();
    if node.kind == AstNodeKind::QuoteExpr {
        for (name, value) in node.binding_names.iter().zip(&node.bindings) {
            let v = quote_binding_to_value(value)?;
            bindings.insert(name.clone(), v);
        }
    }
    vm.eval_runtime_block(&block, bindings)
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
            visibility: Visibility::Internal,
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

fn parse_unary_op(text: &str) -> Result<UnaryOp> {
    match text {
        "-" => Ok(UnaryOp::Neg),
        "not" => Ok(UnaryOp::Not),
        "!" => Ok(UnaryOp::TruthyNot),
        "~" => Ok(UnaryOp::Invert),
        _ => Err(RuntimeError::msg(format!("unknown unary op: {text}"))),
    }
}

fn parse_binary_op(text: &str) -> Result<BinaryOp> {
    match text {
        "+" => Ok(BinaryOp::Add),
        "-" => Ok(BinaryOp::Sub),
        "*" => Ok(BinaryOp::Mul),
        "/" => Ok(BinaryOp::Div),
        "%" => Ok(BinaryOp::Mod),
        "**" => Ok(BinaryOp::Pow),
        "&" => Ok(BinaryOp::BitAnd),
        "|" => Ok(BinaryOp::BitOr),
        "^" => Ok(BinaryOp::BitXor),
        "<<" => Ok(BinaryOp::LShift),
        ">>" => Ok(BinaryOp::RShift),
        "==" => Ok(BinaryOp::Eq),
        "!=" => Ok(BinaryOp::Ne),
        "<" => Ok(BinaryOp::Lt),
        "<=" => Ok(BinaryOp::Le),
        ">" => Ok(BinaryOp::Gt),
        ">=" => Ok(BinaryOp::Ge),
        "in" => Ok(BinaryOp::In),
        "is" => Ok(BinaryOp::Is),
        "is not" => Ok(BinaryOp::IsNot),
        "and" => Ok(BinaryOp::And),
        "or" => Ok(BinaryOp::Or),
        _ => Err(RuntimeError::msg(format!("unknown binary op: {text}"))),
    }
}

pub fn parse_to_ast(source: &str) -> Result<RuntimeAstNode> {
    let program = Parser::parse(source).map_err(|e| RuntimeError::msg(e.to_string()))?;
    Ok(ast_from_block(&program.stmts))
}

pub fn clone_ast_value(v: &Value) -> Result<Value> {
    Ok(Value::RuntimeAst(Arc::new(value_as_ast(v)?)))
}

/// 一元 AST 包装：校验 arity 后调用。
pub fn with_arity1(
    name: &str,
    args: &[Value],
    f: impl FnOnce(&Value) -> Result<Value>,
) -> Result<Value> {
    if args.len() != 1 {
        return Err(RuntimeError::type_err(format!(
            "{name} requires 1 argument"
        )));
    }
    f(&args[0])
}

/// 二元 AST 包装：`(args[0], args[1])` 自然顺序。
pub fn with_arity2(
    name: &str,
    args: &[Value],
    f: impl FnOnce(&Value, &Value) -> Result<Value>,
) -> Result<Value> {
    if args.len() != 2 {
        return Err(RuntimeError::type_err(format!(
            "{name} requires 2 arguments"
        )));
    }
    f(&args[0], &args[1])
}

/// 二元 AST 包装：管道风格，实参顺序翻转 `(args[1], args[0])`。
pub fn with_arity2_flip(
    name: &str,
    args: &[Value],
    f: impl FnOnce(&Value, &Value) -> Result<Value>,
) -> Result<Value> {
    if args.len() != 2 {
        return Err(RuntimeError::type_err(format!(
            "{name} requires 2 arguments"
        )));
    }
    f(&args[1], &args[0])
}

pub fn compose_ast_type_convert(type_ast: &Value, value_ast: &Value) -> Result<Value> {
    let mut node = RuntimeAstNode {
        kind: AstNodeKind::TypeConvert,
        slot_a: Some(Box::new(value_as_ast(type_ast)?)),
        slot_b: Some(Box::new(value_as_ast(value_ast)?)),
        ..default_node()
    };
    std::mem::swap(&mut node.slot_a, &mut node.slot_b);
    Ok(node.into_value())
}

pub fn compose_ast_func_call(callee: &Value, args_vec: &Value) -> Result<Value> {
    compose_ast_call(AstNodeKind::FuncCall, callee, args_vec, "func_call")
}

pub fn compose_ast_macro_call(callee: &Value, args_vec: &Value) -> Result<Value> {
    compose_ast_call(AstNodeKind::MacroCall, callee, args_vec, "macro_call")
}

fn compose_ast_call(
    kind: AstNodeKind,
    callee: &Value,
    args_vec: &Value,
    ctx: &str,
) -> Result<Value> {
    let args = expect_ast_list(args_vec, ctx)?;
    let node = RuntimeAstNode {
        kind,
        slot_a: Some(Box::new(value_as_ast(callee)?)),
        call_args: args
            .into_iter()
            .map(|a| AstCallArg {
                kw_name: String::new(),
                is_kwsplat: false,
                is_splat: false,
                value: a,
            })
            .collect(),
        ..default_node()
    };
    Ok(node.into_value())
}

fn expect_ast_list(v: &Value, ctx: &str) -> Result<Vec<RuntimeAstNode>> {
    let Value::List(lst) = v else {
        return Err(RuntimeError::type_err(format!("{ctx} expects a list")));
    };
    lst.borrow().iter().map(value_as_ast).collect()
}

pub fn ast_vec_push(vec_value: &Value, ast_value: &Value) -> Result<Value> {
    let Value::List(lst) = vec_value else {
        return Err(RuntimeError::type_err("ast_vec_push expects a list"));
    };
    lst.borrow_mut().push(clone_ast_value(ast_value)?);
    Ok(vec_value.clone())
}

pub fn ast_vec_extend(vec_value: &Value, more: &Value) -> Result<Value> {
    let Value::List(lst) = vec_value else {
        return Err(RuntimeError::type_err("ast_vec_extend expects a list"));
    };
    let more_nodes = expect_ast_list(more, "ast_vec_extend")?;
    let mut borrow = lst.borrow_mut();
    for n in more_nodes {
        borrow.push(Value::RuntimeAst(Arc::new(n)));
    }
    Ok(vec_value.clone())
}

pub fn ast_struct_value(vm: &Vm, v: &Value) -> Result<Value> {
    let node = value_as_ast(v)?;
    runtime_ast_to_struct(vm, &node)
}

fn runtime_ast_to_struct(vm: &Vm, node: &RuntimeAstNode) -> Result<Value> {
    let ast_field = |slot: Option<&RuntimeAstNode>| -> Value {
        slot.map_or(Value::None, |n| n.clone().into_value())
    };
    let call_args_list = |args: &[AstCallArg]| -> Value {
        Value::List(Shared::new(
            args.iter().map(|a| a.value.clone().into_value()).collect(),
        ))
    };

    let (name, slots): (&str, Vec<Value>) = match node.kind {
        AstNodeKind::Number => ("AstNumber", vec![Value::Text(node.text.clone())]),
        AstNodeKind::String => ("AstString", vec![Value::Text(node.text.clone())]),
        AstNodeKind::Bool => ("AstBool", vec![Value::Bool(node.bool_val)]),
        AstNodeKind::VarRef => ("AstVarRef", vec![Value::Text(node.text.clone())]),
        AstNodeKind::Unary => (
            "AstUnary",
            vec![
                Value::Text(node.text.clone()),
                ast_field(node.slot_a.as_deref()),
            ],
        ),
        AstNodeKind::Binary => (
            "AstBinary",
            vec![
                Value::Text(node.text.clone()),
                ast_field(node.slot_a.as_deref()),
                ast_field(node.slot_b.as_deref()),
            ],
        ),
        AstNodeKind::FuncCall => (
            "AstFuncCall",
            vec![
                ast_field(node.slot_a.as_deref()),
                call_args_list(&node.call_args),
            ],
        ),
        AstNodeKind::MacroCall => (
            "AstMacroCall",
            vec![
                ast_field(node.slot_a.as_deref()),
                call_args_list(&node.call_args),
            ],
        ),
        AstNodeKind::MemberAccess => (
            "AstMemberAccess",
            vec![
                ast_field(node.slot_a.as_deref()),
                Value::Text(node.text.clone()),
            ],
        ),
        AstNodeKind::TypeConvert => (
            "AstTypeConvert",
            vec![
                ast_field(node.slot_a.as_deref()),
                ast_field(node.slot_b.as_deref()),
            ],
        ),
        AstNodeKind::IndexAccess => (
            "AstIndexAccess",
            vec![
                ast_field(node.slot_a.as_deref()),
                ast_field(node.slot_b.as_deref()),
            ],
        ),
        AstNodeKind::Vector => (
            "AstVector",
            vec![Value::List(Shared::new(
                node.children
                    .iter()
                    .map(|c| c.clone().into_value())
                    .collect(),
            ))],
        ),
        AstNodeKind::QuoteExpr => (
            "AstQuote",
            vec![
                ast_field(node.slot_a.as_deref()),
                Value::List(Shared::new(
                    node.bindings
                        .iter()
                        .map(|b| b.clone().into_value())
                        .collect(),
                )),
            ],
        ),
        _ if node.kind != AstNodeKind::Unknown => ("AstNode", Vec::new()),
        other => {
            return Err(RuntimeError::msg(format!(
                "cannot convert AST kind {other:?} to struct"
            )))
        }
    };

    make_struct_instance(vm, name, slots)
}

fn make_struct_instance(vm: &Vm, name: &str, slots: Vec<Value>) -> Result<Value> {
    let def = vm
        .struct_defs
        .get(name)
        .ok_or_else(|| RuntimeError::msg(format!("unknown struct type: {name}")))?;
    Ok(Value::Struct(Arc::new(StructInstance {
        def,
        slots: crate::shared::SyncCell::new(slots),
        generic_args: Vec::new(),
    })))
}

pub fn register_ast_struct_types(vm: &mut Vm) {
    let defs = [
        ("AstNode", None, vec![]),
        ("AstNumber", Some("AstNode"), vec![("value", "text")]),
        ("AstString", Some("AstNode"), vec![("value", "text")]),
        ("AstBool", Some("AstNode"), vec![("value", "bool")]),
        ("AstVarRef", Some("AstNode"), vec![("name", "text")]),
        (
            "AstUnary",
            Some("AstNode"),
            vec![("op", "text"), ("operand", "AST")],
        ),
        (
            "AstBinary",
            Some("AstNode"),
            vec![("op", "text"), ("left", "AST"), ("right", "AST")],
        ),
        (
            "AstFuncCall",
            Some("AstNode"),
            vec![("callee", "AST"), ("args", "list")],
        ),
        (
            "AstMacroCall",
            Some("AstNode"),
            vec![("callee", "AST"), ("args", "list")],
        ),
        (
            "AstMemberAccess",
            Some("AstNode"),
            vec![("object", "AST"), ("member", "text")],
        ),
        (
            "AstTypeConvert",
            Some("AstNode"),
            vec![("type_expr", "AST"), ("value", "AST")],
        ),
        (
            "AstIndexAccess",
            Some("AstNode"),
            vec![("object", "AST"), ("index", "AST")],
        ),
        ("AstVector", Some("AstNode"), vec![("elements", "list")]),
        (
            "AstQuote",
            Some("AstNode"),
            vec![("body", "AST"), ("bindings", "list")],
        ),
    ];

    for (name, base, fields) in defs {
        vm.struct_defs.entry_or_insert_with(name.to_string(), || {
            Arc::new(StructDef {
                display_name: crate::value::struct_display_name(name),
                name: name.to_string(),
                base: base.map(str::to_string),
                fields: fields.iter().map(|(f, _)| f.to_string()).collect(),
                mutable_fields: fields.iter().map(|_| false).collect(),
                typed: false,
                field_types: fields.iter().map(|_| FieldTypeInfo::default()).collect(),
                field_defaults: Vec::new(),
                type_params: Vec::new(),
                native_layout: None,
                methods: std::collections::HashMap::new(),
                overloads: std::collections::HashMap::new(),
            })
        });
        vm.globals
            .or_insert_with(name.to_string(), || Value::type_ref(name));
    }
    vm.globals
        .or_insert_with("AST".to_string(), || Value::type_ref("AST"));
}

pub fn check_macro_param_ast_kind(param_type: &Expr, ast: &RuntimeAstNode) -> Result<()> {
    let Some(name) = crate::types::static_type_value_from_expr(param_type)
        .and_then(|v| crate::types::type_value_base(&v).map(str::to_string))
    else {
        return Ok(());
    };
    let Some(expected) = annotation_to_kind(&name) else {
        return Ok(());
    };
    if ast.kind != expected {
        return Err(RuntimeError::msg(format!(
            "macro parameter expected AST node kind {name}, got {:?}",
            ast.kind
        )));
    }
    Ok(())
}
