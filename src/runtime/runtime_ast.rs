//! 宏 / quote / eval 用的运行时 AST 值。

use std::sync::Arc;

use crate::ast::{Block, Expr, Stmt};
use crate::error::RuntimeError;
use crate::frontend::token::Token;
use crate::parser::Parser;
use crate::value::Value;
use crate::Result;

mod compose;
mod convert;
mod eval;
mod ops;

pub use compose::{
    ast_struct_value, ast_vec_extend, ast_vec_push, check_macro_param_ast_kind, clone_ast_value,
    compose_ast_func_call, compose_ast_macro_call, compose_ast_type_convert,
    register_ast_struct_types, with_arity1, with_arity2, with_arity2_flip,
};
pub use convert::{ast_from_block, ast_from_expr, ast_from_stmt, ast_to_source, value_as_ast};
pub(crate) use convert::{ast_to_block, ast_to_expr};
pub use eval::{
    bind_quote_node, bind_value_to_source, binding_var_name_for_quote, capture_quote_binding_value,
    eval_ast_value, quote_ast, quote_binding_to_value, value_to_quote_binding_ast, walk_ast_nodes,
    BindSource,
};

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

pub(super) const fn default_node() -> RuntimeAstNode {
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

pub fn parse_to_ast(source: &str) -> Result<RuntimeAstNode> {
    let program = Parser::parse(source).map_err(|e| RuntimeError::msg(e.to_string()))?;
    Ok(ast_from_block(&program.stmts))
}
