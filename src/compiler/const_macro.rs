//! `const macro` 编译期展开（design-token-macros.md §4.4）。
//!
//! 流程：收集文件内的 `const macro` 声明（先声明后使用、后定义覆盖），
//! 在临时 VM 中把宏体编译为普通函数；按源码顺序遍历 AST，遇到绑定到
//! const macro 的 `name{...}` 调用点，用临时 VM 执行宏函数
//! （token 串入参），产物 AST 原地替换调用节点。产物中的嵌套 const
//! 调用在遍历中继续展开，直到处理完成。
//!
//! 产物提取：`quote` 运行期节点优先取 `syntax` 缓存的前端 AST，
//! 否则用 `ast_to_expr` / `ast_to_block` 反向转换。
//!
//! 预算：单文件累计展开次数 100000，超限报 `E_EXPAND_BUDGET`。

use std::collections::HashMap;
use std::sync::Arc;

use crate::error::RuntimeError;
use crate::frontend::ast::{Block, Expr, ExprKind, LocatedStmt, Program, Stmt};
use crate::frontend::token::Token;
use crate::runtime::runtime_ast::{self, AstSyntax};
use crate::runtime::value::Value;
use crate::runtime::vm::Vm;
use crate::shared::Shared;

/// 预算上限：单文件累计展开次数（§4.4 E_EXPAND_BUDGET）。
const EXPAND_BUDGET: usize = 100_000;

type Result<T> = std::result::Result<T, RuntimeError>;

/// const macro 展开主入口。原地修改 `program`。
/// 返回本单元声明的 const macro 名（供运行期 `load_macro` 专用错误诊断）。
pub fn expand_const_macros(program: &mut Program, file: &str) -> Result<Vec<String>> {
    // 1. 收集 const macro 声明。运行期 macro 声明保持原样（走运行期 eval
    //    路径）；const macro 声明稍后从 AST 移除（codegen 不得见到，§11）。
    let mut has_const = false;
    for located in &program.stmts {
        if let Stmt::MacroDecl { is_const: true, .. } = &located.stmt {
            has_const = true;
            break;
        }
    }
    if !has_const {
        return Ok(Vec::new());
    }
    let mut names: Vec<String> = Vec::new();
    for located in &program.stmts {
        if let Stmt::MacroDecl {
            name,
            is_const: true,
            ..
        } = &located.stmt
        {
            names.push(name.clone());
        }
    }

    // 2. 临时 VM：把每个 const macro 声明包装为普通 `func` 编译执行
    //    （Value::Macro 不允许直接调用；宏体内容与普通函数语义兼容）。
    //    临时 VM 编译路径中不再有 const 声明，不会重入展开流程。
    let mut vm = Vm::new();
    let mut decl_src = String::new();
    for located in &program.stmts {
        if let Stmt::MacroDecl {
            name,
            param_name,
            body,
            ..
        } = &located.stmt
        {
            let rendered_body = crate::frontend::fmt::format_program(&Program {
                stmts: body.clone(),
            });
            decl_src.push_str(&format!(
                "func {name}({param_name}) {{\n{rendered_body}\n}}\n"
            ));
        }
    }
    crate::run_source_in_vm(&mut vm, &decl_src, "<const-macro>")
        .map_err(|e| RuntimeError::msg(format!("const macro 编译失败: {}", e.message())))?;
    let mut funcs: HashMap<String, Value> = HashMap::new();
    for name in &names {
        let f = vm.get_binding(name).map_err(|e| {
            RuntimeError::msg(format!("const macro `{name}` 编译失败: {}", e.message()))
        })?;
        funcs.insert(name.clone(), f);
    }

    // 3. 展开顶层语句列表；随后移除 const macro 声明（codegen 不得见到）。
    let mut ctx = Expander {
        vm: &mut vm,
        funcs,
        budget: EXPAND_BUDGET,
        file: file.to_string(),
    };
    expand_stmt_list(&mut ctx, &mut program.stmts)?;
    program
        .stmts
        .retain(|located| !matches!(&located.stmt, Stmt::MacroDecl { is_const: true, .. }));
    Ok(names)
}

struct Expander<'a> {
    vm: &'a mut Vm,
    funcs: HashMap<String, Value>,
    budget: usize,
    file: String,
}

/// 宏展开产物：单表达式 / 单语句 / 语句块。
enum MacroProduct {
    Expr(Expr),
    Stmt(Box<Stmt>),
    Block(Block),
}

impl Expander<'_> {
    /// 执行 const macro 调用点：`f(<token 串>)` → AST → 前端 AST。
    fn expand_call(
        &mut self,
        name: &str,
        tokens: &[Token],
        line: usize,
        column: usize,
    ) -> Result<MacroProduct> {
        let Some(func) = self.funcs.get(name).cloned() else {
            return Err(RuntimeError::msg(format!(
                "宏 `{name}` 在此处不可见；宏须先声明后使用"
            )));
        };
        if self.budget == 0 {
            return Err(RuntimeError::msg("宏展开超过预算（轮数/节点数）"));
        }
        self.budget -= 1;
        let args: Vec<Value> = tokens
            .iter()
            .map(|t| Value::Token(Arc::new(t.clone())))
            .collect();
        let wrap = |e: RuntimeError| {
            RuntimeError::msg(format!(
                "在宏 {name} 展开中（调用于 {}:{line}:{column}）: {}",
                self.file,
                e.message()
            ))
        };
        let Value::Function(func) = func else {
            return Err(RuntimeError::msg(format!(
                "`{name}` 不是宏（const macro 表损坏）"
            )));
        };
        let result = self
            .vm
            .call_user_function(func, vec![Value::List(Shared::new(args))])
            .map_err(wrap)?;
        let node = runtime_ast::value_as_ast(&result).map_err(wrap)?;
        // 节点 → 前端 AST（优先 syntax 缓存）。
        if let Some(syntax) = node.syntax.as_deref() {
            match syntax {
                AstSyntax::Expr(e) => {
                    return Ok(MacroProduct::Expr(patch_expr_loc(e.clone(), line, column)));
                }
                AstSyntax::Stmt(s) => {
                    return Ok(MacroProduct::Stmt(s.clone()));
                }
                AstSyntax::Block(b) => {
                    return Ok(MacroProduct::Block(patch_block_loc(b, line, column)));
                }
            }
        }
        // fallback：从节点数据反向转换。
        if let Ok(expr) = runtime_ast::ast_to_expr(&node) {
            return Ok(MacroProduct::Expr(patch_expr_loc(expr, line, column)));
        }
        if let Ok(block) = runtime_ast::ast_to_block(&node) {
            return Ok(MacroProduct::Block(patch_block_loc(&block, line, column)));
        }
        Err(RuntimeError::msg(format!(
            "在宏 {name} 展开中（调用于 {}:{line}:{column}）: 展开结果种类与该位置不匹配",
            self.file
        )))
    }
}

/// 展开产物位置继承调用点（§7.3）：只 patch 顶层节点，
/// 内部节点保留模板原位置（便于定位模板内部的错误）。
fn patch_expr_loc(mut e: Expr, line: usize, column: usize) -> Expr {
    e.loc.line = line.max(1);
    e.loc.column = column;
    e
}

fn patch_block_loc(block: &Block, line: usize, column: usize) -> Block {
    block
        .iter()
        .map(|located| LocatedStmt {
            line,
            column,
            stmt: located.stmt.clone(),
        })
        .collect()
}

/// 递归展开一个语句列表（含列表级 splice 与语句位置替换）。
fn expand_stmt_list(ctx: &mut Expander<'_>, stmts: &mut Vec<LocatedStmt>) -> Result<()> {
    let mut i = 0;
    while i < stmts.len() {
        // 语句位置的宏调用（splice 需要列表级访问）。
        let line = stmts[i].line;
        let column = stmts[i].column;
        if let Stmt::Expr(expr) = &mut stmts[i].stmt {
            if let ExprKind::MacroCall { name, tokens, .. } = &expr.kind {
                // 只展开 const macro；运行期宏调用留给 codegen 的 eval 路径。
                if ctx.funcs.contains_key(name) {
                    let product = ctx.expand_call(name, tokens, line, column)?;
                    match product {
                        MacroProduct::Expr(e) => {
                            stmts[i].stmt = Stmt::Expr(e);
                        }
                        MacroProduct::Stmt(s) => {
                            stmts[i].stmt = *s;
                        }
                        MacroProduct::Block(b) => {
                            // 语句块产物：原地 splice；continue 让 splice 后的
                            // 当前位重新处理（产物仍可能含 const 调用）。
                            let tail = stmts.split_off(i + 1);
                            stmts.pop();
                            stmts.extend(b);
                            stmts.extend(tail);
                            continue;
                        }
                    }
                }
            }
        }
        expand_stmt(ctx, &mut stmts[i].stmt)?;
        i += 1;
    }
    Ok(())
}

/// 展开单个语句：块字段递归进 expand_stmt_list；其余字段递归表达式。
fn expand_stmt(ctx: &mut Expander<'_>, stmt: &mut Stmt) -> Result<()> {
    match stmt {
        Stmt::If {
            cond,
            then_block,
            elifs,
            else_block,
            ..
        } => {
            expand_expr(ctx, cond)?;
            expand_stmt_list(ctx, then_block)?;
            for (c, b) in elifs {
                expand_expr(ctx, c)?;
                expand_stmt_list(ctx, b)?;
            }
            if let Some(b) = else_block {
                expand_stmt_list(ctx, b)?;
            }
        }
        Stmt::While { cond, body, .. } => {
            expand_expr(ctx, cond)?;
            expand_stmt_list(ctx, body)?;
        }
        Stmt::Loop { count, body, .. } => {
            if let Some(c) = count {
                expand_expr(ctx, c)?;
            }
            expand_stmt_list(ctx, body)?;
        }
        Stmt::For {
            items,
            body,
            else_block,
            ..
        } => {
            expand_for_items(ctx, items)?;
            expand_stmt_list(ctx, body)?;
            if let Some(b) = else_block {
                expand_stmt_list(ctx, b)?;
            }
        }
        Stmt::FuncDecl { body, .. } => {
            expand_stmt_list(ctx, body)?;
        }
        Stmt::Defer(body) => {
            expand_stmt_list(ctx, body)?;
        }
        Stmt::Try {
            body,
            catches,
            else_block,
        } => {
            expand_stmt_list(ctx, body)?;
            for c in catches {
                expand_stmt_list(ctx, &mut c.body)?;
            }
            if let Some(b) = else_block {
                expand_stmt_list(ctx, b)?;
            }
        }
        Stmt::Match {
            subject,
            cases,
            else_block,
        } => {
            expand_expr(ctx, subject)?;
            for case in cases {
                expand_match_case(ctx, case)?;
            }
            if let Some(b) = else_block {
                expand_stmt_list(ctx, b)?;
            }
        }
        Stmt::With { context, body, .. } => {
            expand_expr(ctx, context)?;
            expand_stmt_list(ctx, body)?;
        }
        Stmt::FriendFuncDecl {
            params,
            return_type,
            return_wrapper,
            body,
            ..
        } => {
            if let Some(params) = params {
                expand_params(ctx, params)?;
            }
            if let Some(t) = return_type {
                expand_expr(ctx, t)?;
            }
            if let Some(w) = return_wrapper {
                expand_expr(ctx, w)?;
            }
            if let Some(b) = body {
                expand_stmt_list(ctx, b)?;
            }
        }
        Stmt::MacroDecl { body, .. } => {
            // 运行期 macro 声明的宏体不属于调用者作用域，跳过。
            let _ = body;
        }
        other => {
            expand_stmt_exprs(ctx, other)?;
        }
    }
    Ok(())
}

fn expand_params(
    ctx: &mut Expander<'_>,
    params: &mut [crate::frontend::ast::FuncParam],
) -> Result<()> {
    for p in params {
        if let Some(t) = &mut p.type_expr {
            expand_expr(ctx, t)?;
        }
        if let Some(d) = &mut p.default_expr {
            expand_expr(ctx, d)?;
        }
    }
    Ok(())
}

fn expand_match_case(
    ctx: &mut Expander<'_>,
    case: &mut crate::frontend::ast::MatchCase,
) -> Result<()> {
    expand_stmt_list(ctx, &mut case.body)?;
    Ok(())
}

/// 遍历非块语句中的全部表达式。
fn expand_stmt_exprs(ctx: &mut Expander<'_>, stmt: &mut Stmt) -> Result<()> {
    match stmt {
        Stmt::VarDecl {
            type_expr, init, ..
        } => {
            if let Some(t) = type_expr {
                expand_expr(ctx, t)?;
            }
            if let Some(e) = init {
                expand_expr(ctx, e)?;
            }
        }
        Stmt::DestructDecl { init, .. } => {
            expand_expr(ctx, init)?;
        }
        Stmt::Assign { target: _, value } => {
            expand_expr(ctx, value)?;
        }
        Stmt::DestructAssign { value, .. } => {
            expand_expr(ctx, value)?;
        }
        Stmt::Return(e) | Stmt::Yield(e) => {
            if let Some(e) = e {
                expand_expr(ctx, e)?;
            }
        }
        Stmt::YieldFrom(e) | Stmt::Throw(e) => {
            expand_expr(ctx, e)?;
        }
        Stmt::Expr(e) => {
            expand_expr(ctx, e)?;
        }
        Stmt::StructDecl {
            layout: Some(e), ..
        } => {
            expand_expr(ctx, e)?;
        }
        _ => {}
    }
    Ok(())
}

fn expand_for_items(
    ctx: &mut Expander<'_>,
    items: &mut [crate::frontend::ast::ForItem],
) -> Result<()> {
    for item in items {
        expand_expr(ctx, &mut item.iterable)?;
    }
    Ok(())
}

/// 表达式位置的宏调用展开 + 递归子表达式。
fn expand_expr(ctx: &mut Expander<'_>, expr: &mut Expr) -> Result<()> {
    if let ExprKind::MacroCall { name, tokens, .. } = &expr.kind {
        // 只展开 const macro；运行期宏调用留给 codegen 的 eval 路径。
        if !ctx.funcs.contains_key(name) {
            // 非调用宏的子表达式仍需递归（嵌套 const 调用）。
            // name/tokens 保留原样，交给运行期。
        } else {
            let line = expr.loc.line;
            let column = expr.loc.column;
            let product = ctx.expand_call(name, tokens, line, column)?;
            // 表达式位置接受单表达式产物；单表达式语句产物（quote 模板
            // `{ t }` 经 ast_from_block 退化为 Stmt）等价解包。
            let mut e = match product {
                MacroProduct::Expr(e) => e,
                MacroProduct::Stmt(s) => match *s {
                    Stmt::Expr(inner) => inner,
                    other => {
                        let _ = other;
                        return Err(RuntimeError::msg("宏展开结果种类与该位置不匹配"));
                    }
                },
                MacroProduct::Block(b) => {
                    // quote 模板总是产 Block 语法：单表达式块在表达式位置解包。
                    if b.len() == 1 {
                        if let Stmt::Expr(inner) = &b[0].stmt {
                            let mut inner = inner.clone();
                            expand_expr(ctx, &mut inner)?;
                            expr.kind = inner.kind;
                            expr.loc = inner.loc;
                            return Ok(());
                        }
                    }
                    return Err(RuntimeError::msg("宏展开结果种类与该位置不匹配"));
                }
            };
            // 产物中可能仍有 const 调用：继续展开。
            expand_expr(ctx, &mut e)?;
            expr.kind = e.kind;
            expr.loc = e.loc;
            return Ok(());
        }
    }
    expand_expr_children(ctx, expr)
}

/// 递归遍历 ExprKind 的全部子表达式。
fn expand_expr_children(ctx: &mut Expander<'_>, expr: &mut Expr) -> Result<()> {
    match &mut expr.kind {
        ExprKind::Unary { operand, .. }
        | ExprKind::Handle { operand }
        | ExprKind::Go { operand }
        | ExprKind::Snap { operand }
        | ExprKind::TryPropagate { operand }
        | ExprKind::Await { operand } => {
            expand_expr(ctx, operand)?;
        }
        ExprKind::Binary { left, right, .. } => {
            expand_expr(ctx, left)?;
            expand_expr(ctx, right)?;
        }
        ExprKind::Call { callee, args } => {
            expand_expr(ctx, callee)?;
            for arg in args {
                expand_expr(ctx, &mut arg.value)?;
            }
        }
        ExprKind::Member { object, .. } => {
            expand_expr(ctx, object)?;
        }
        ExprKind::Index { object, index } => {
            expand_expr(ctx, object)?;
            expand_expr(ctx, index)?;
        }
        ExprKind::Slice {
            object,
            start,
            end,
            step,
        } => {
            expand_expr(ctx, object)?;
            if let Some(e) = start {
                expand_expr(ctx, e)?;
            }
            if let Some(e) = end {
                expand_expr(ctx, e)?;
            }
            if let Some(e) = step {
                expand_expr(ctx, e)?;
            }
        }
        ExprKind::TypeConvert { type_expr, value } => {
            expand_expr(ctx, type_expr)?;
            expand_expr(ctx, value)?;
        }
        ExprKind::List(items) | ExprKind::Tuple(items) | ExprKind::Set(items) => {
            for e in items {
                expand_expr(ctx, e)?;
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
            expand_expr(ctx, elem)?;
            expand_for_items(ctx, items)?;
            for g in guards {
                expand_expr(ctx, g)?;
            }
        }
        ExprKind::Dict(pairs) => {
            for (k, v) in pairs {
                expand_expr(ctx, k)?;
                expand_expr(ctx, v)?;
            }
        }
        ExprKind::DictComp {
            key,
            value,
            items,
            guards,
        } => {
            expand_expr(ctx, key)?;
            expand_expr(ctx, value)?;
            expand_for_items(ctx, items)?;
            for g in guards {
                expand_expr(ctx, g)?;
            }
        }
        ExprKind::IfThenElse {
            cond,
            then_expr,
            else_expr,
        } => {
            expand_expr(ctx, cond)?;
            expand_expr(ctx, then_expr)?;
            expand_expr(ctx, else_expr)?;
        }
        ExprKind::ParFor { items, body } => {
            expand_for_items(ctx, items)?;
            expand_stmt_list(ctx, body)?;
        }
        ExprKind::ParBlock { exprs } => {
            for e in exprs {
                expand_expr(ctx, e)?;
            }
        }
        ExprKind::Select { cases, else_block } => {
            for case in cases {
                expand_expr(ctx, &mut case.event)?;
                expand_stmt_list(ctx, &mut case.body)?;
            }
            if let Some(b) = else_block {
                expand_stmt_list(ctx, b)?;
            }
        }
        ExprKind::NamedAssign { value, .. } => {
            expand_expr(ctx, value)?;
        }
        ExprKind::DoFunc {
            return_type,
            return_wrapper,
            body,
            ..
        } => {
            if let Some(t) = return_type {
                expand_expr(ctx, t)?;
            }
            if let Some(w) = return_wrapper {
                expand_expr(ctx, w)?;
            }
            expand_stmt_list(ctx, body)?;
        }
        ExprKind::Pipeline { left, right, .. } => {
            expand_expr(ctx, left)?;
            expand_expr(ctx, right)?;
        }
        ExprKind::Quote { body, .. } | ExprKind::QuoteToken { body, .. } => {
            expand_stmt_list(ctx, body)?;
        }
        ExprKind::Match {
            subject,
            cases,
            else_block,
        } => {
            expand_expr(ctx, subject)?;
            for case in cases {
                expand_match_case(ctx, case)?;
            }
            if let Some(b) = else_block {
                expand_stmt_list(ctx, b)?;
            }
        }
        ExprKind::FString(parts) => {
            for part in parts {
                if let crate::frontend::ast::FStringPart::Expr(e) = part {
                    expand_expr(ctx, e)?;
                }
            }
        }
        // 叶子：Number/String/Bool/None/Var/Placeholder/MacroCall(已在上面
        // 处理)/Bytes/Const/Suspend。
        _ => {}
    }
    Ok(())
}
