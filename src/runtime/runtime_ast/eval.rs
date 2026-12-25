//! quote / bind / eval 求值：卫生名重命名、占位符绑定替换与运行时求值。

use std::collections::HashMap;
use std::sync::Arc;

use crate::ast::{Block, Expr, ExprKind, LocatedStmt, Stmt};
use crate::error::RuntimeError;
use crate::frontend::token::Token;
use crate::shared::Shared;
use crate::value::Value;
use crate::vm::Vm;
use crate::Result;

use super::convert::{ast_from_block, ast_from_expr, ast_from_stmt, ast_to_block, ast_to_expr};
use super::{default_node, AstNodeKind, AstSyntax, RuntimeAstNode};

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
        Value::Sized(n) => Ok(RuntimeAstNode {
            kind: AstNodeKind::Number,
            text: n.display_string(),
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
        AstNodeKind::Number => crate::value::number_literal(&node.text),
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
