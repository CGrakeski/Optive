//! 名字 / `std.*` 导出 / 已知 arity。不启动 VM，不做类型推断。

use std::collections::{HashMap, HashSet};

use crate::ast::{
    Block, CallArg, CatchPattern, DelTarget, DestructElem, DestructPattern, Expr, ExprKind, LValue,
    LocatedStmt, ModuleRef, Pattern, PatternElem, Program, Stmt,
};
use crate::type_registry;

use crate::api_registry::{
    builtin_arity, known_std_export, known_std_module, split_std_spec, std_arity, std_module,
    std_root_item, StdRootItem, BUILTINS, BUILTIN_KEYWORDS, PREDEFINED_GLOBALS,
};

pub type Diag = (usize, usize, String);

pub fn analyze_program(program: &Program) -> Vec<Diag> {
    let mut cx = Cx {
        scopes: vec![global_names()],
        user_signatures: vec![HashMap::new()],
        std_bindings: vec![HashMap::new()],
        user_bindings: vec![HashSet::new()],
        known_types: vec![HashMap::new()],
        diags: Vec::new(),
    };
    walk_block(&program.stmts, &mut cx);
    cx.diags
}

/// `import std.math` / `use std.math.{ sin }` 引入的 std 绑定。
///
/// 名字取自 registry 静态表，避免每次 hoist 再分配 `String`。
#[derive(Clone, Copy)]
enum StdBinding {
    /// 绑定到整个子模块，如 `import std.math` 后的 `math`。
    Module(&'static str),
    /// 绑定到单个导出，如 `use std.math.{ sin }` 后的 `sin`。
    Export {
        module: &'static str,
        name: &'static str,
    },
}

#[derive(Clone)]
struct ParameterSignature {
    name: String,
    required: bool,
    hard_type: Option<String>,
}

#[derive(Clone)]
struct UserSignature {
    parameters: Vec<ParameterSignature>,
    variadic: bool,
    keyword_variadic: bool,
}

struct Cx {
    scopes: Vec<HashSet<String>>,
    user_signatures: Vec<HashMap<String, UserSignature>>,
    /// 本地名 → std 绑定。std 路径校验与 arity 检查都从这里取归属。
    std_bindings: Vec<HashMap<String, StdBinding>>,
    /// 各词法作用域内由用户声明的名字；arity 检查据此跳过 builtin 表。
    user_bindings: Vec<HashSet<String>>,
    /// Flow-safe local knowledge: strong bindings/parameters and immutable
    /// bindings whose initializer type is statically obvious.
    known_types: Vec<HashMap<String, String>>,
    diags: Vec<Diag>,
}

impl Cx {
    fn define(&mut self, name: impl Into<String>) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.into());
        }
    }

    fn define_user(&mut self, name: impl Into<String>) {
        let name = name.into();
        if let Some(scope) = self.user_bindings.last_mut() {
            scope.insert(name.clone());
        }
        self.define(name);
    }

    fn is_defined(&self, name: &str) -> bool {
        self.scopes.iter().rev().any(|s| s.contains(name))
    }

    fn push(&mut self) {
        self.scopes.push(HashSet::new());
        self.user_signatures.push(HashMap::new());
        self.user_bindings.push(HashSet::new());
        self.std_bindings.push(HashMap::new());
        self.known_types.push(HashMap::new());
    }

    fn pop(&mut self) {
        self.scopes.pop();
        self.user_signatures.pop();
        self.user_bindings.pop();
        self.std_bindings.pop();
        self.known_types.pop();
    }

    fn define_user_signature(&mut self, name: &str, params: &[crate::ast::FuncParam]) {
        let signature = UserSignature {
            parameters: params
                .iter()
                .filter(|param| !param.is_variadic && !param.is_kwvariadic)
                .map(|param| ParameterSignature {
                    name: param.name.clone(),
                    required: param.default_expr.is_none(),
                    hard_type: param
                        .type_strong
                        .then(|| param.type_expr.as_ref().and_then(type_name))
                        .flatten(),
                })
                .collect(),
            variadic: params.iter().any(|param| param.is_variadic),
            keyword_variadic: params.iter().any(|param| param.is_kwvariadic),
        };
        if let Some(scope) = self.user_signatures.last_mut() {
            scope.insert(name.to_string(), signature);
        }
    }

    fn user_signature(&self, name: &str) -> Option<&UserSignature> {
        self.user_signatures
            .iter()
            .rev()
            .find_map(|scope| scope.get(name))
    }

    fn is_user_bound_path(&self, path: &str) -> bool {
        let head = path.split('.').next().unwrap_or(path);
        self.user_bindings
            .iter()
            .rev()
            .any(|scope| scope.contains(head))
    }

    fn std_binding(&self, name: &str) -> Option<StdBinding> {
        self.std_bindings
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).copied())
    }

    fn define_std_binding(&mut self, name: String, binding: StdBinding) {
        if let Some(scope) = self.std_bindings.last_mut() {
            scope.insert(name, binding);
        }
    }

    fn define_known_type(&mut self, name: &str, ty: Option<String>) {
        if let (Some(scope), Some(ty)) = (self.known_types.last_mut(), ty) {
            scope.insert(name.to_string(), ty);
        }
    }

    fn known_type(&self, name: &str) -> Option<&str> {
        self.known_types
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).map(String::as_str))
    }

    /// 把调用路径解析为 `(std 模块, 导出)`，供 arity 检查。
    ///
    /// 覆盖三种写法：全限定 `std.math.sin`、模块别名后的 `math.sin`、
    /// 导出别名后的 `sin`。不是 std 调用时返回 `None`。
    fn std_call_spec<'a>(&'a self, path: &'a str) -> Option<(&'a str, &'a str)> {
        if let Some((m, exp)) = split_std_spec(path) {
            // `std.math.sin` → ("math", "sin")；`std.concat` 是根导出 → ("", "concat")。
            return Some(match exp {
                Some(e) => (m, e),
                None => ("", m),
            });
        }
        if let Some((head, exp)) = path.split_once('.') {
            if let Some(StdBinding::Module(module)) = self.std_binding(head) {
                return Some((module, exp));
            }
        }
        if let Some(StdBinding::Export { module, name }) = self.std_binding(path) {
            return Some((module, name));
        }
        None
    }
}

fn global_names() -> HashSet<String> {
    let mut s = HashSet::new();
    s.insert("__cancel_flag__".into());
    for (n, _) in BUILTINS {
        s.insert((*n).to_string());
    }
    for (n, _) in PREDEFINED_GLOBALS {
        s.insert((*n).to_string());
    }
    for n in type_registry::global_type_names() {
        s.insert(n.to_string());
    }
    s.insert("self".into());
    s.insert("_".into());
    s
}

fn walk_block(stmts: &Block, cx: &mut Cx) {
    for st in stmts {
        hoist_stmt(&st.stmt, cx);
    }
    for st in stmts {
        walk_stmt(st, cx);
    }
}

fn hoist_stmt(stmt: &Stmt, cx: &mut Cx) {
    match stmt {
        Stmt::FuncDecl { name, params, .. } => {
            cx.define_user(name.clone());
            cx.define_user_signature(name, params);
        }
        Stmt::StructDecl {
            name,
            fields,
            methods,
            ..
        } => {
            cx.define_user(name.clone());
            if let Some(initializer) = methods
                .iter()
                .find(|method| method.name == "__init__" && !method.overload)
            {
                let params: Vec<_> = initializer
                    .params
                    .iter()
                    .filter(|param| param.name != "self")
                    .cloned()
                    .collect();
                cx.define_user_signature(name, &params);
            } else if !methods.iter().any(|method| method.name == "__init__") {
                let params: Vec<_> = fields
                    .iter()
                    .map(|field| crate::ast::FuncParam {
                        name: field.name.clone(),
                        pattern: None,
                        is_variadic: false,
                        is_kwvariadic: false,
                        implicit: false,
                        type_expr: field.type_expr.clone(),
                        type_strong: field.type_strong,
                        default_expr: field.default_expr.clone(),
                    })
                    .collect();
                cx.define_user_signature(name, &params);
            }
        }
        Stmt::FriendFuncDecl { name, .. }
        | Stmt::EnumDecl { name, .. }
        | Stmt::VariantDecl { name, .. }
        | Stmt::MacroDecl { name, .. } => cx.define_user(name.clone()),
        Stmt::ProtocolDecl { name, .. } => cx.define(name.clone()),
        Stmt::Import { path, alias, .. } => {
            let key = alias.as_deref().unwrap_or(path.as_str());
            let short = key.rsplit('.').next().unwrap_or(key);
            cx.define(short.to_string());
            if let Some(m) = std_module(path) {
                cx.define_std_binding(short.to_string(), StdBinding::Module(m));
            }
        }
        Stmt::Use { module, items } => {
            for it in items {
                let local = it.alias.as_deref().unwrap_or(it.name.as_str());
                cx.define(local.to_string());
                let binding = match module {
                    // `use std.{ x }`：x 是子模块或 std 根导出。
                    ModuleRef::Qualified(parts) if parts.as_slice() == ["std"] => {
                        std_root_item(&it.name).map(|item| match item {
                            StdRootItem::Module(m) => StdBinding::Module(m),
                            StdRootItem::Export(n) => StdBinding::Export {
                                module: "",
                                name: n,
                            },
                        })
                    }
                    // `use std.math.{ sin }`：已知模块的单个导出。
                    ModuleRef::Qualified(parts) if parts.len() == 2 && parts[0] == "std" => {
                        let m = parts[1].as_str();
                        match (known_std_module(m), known_std_export(m, &it.name)) {
                            (Some(module), Some(name)) => Some(StdBinding::Export { module, name }),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                if let Some(b) = binding {
                    cx.define_std_binding(local.to_string(), b);
                }
            }
        }
        _ => {}
    }
}

fn walk_stmt(st: &LocatedStmt, cx: &mut Cx) {
    match &st.stmt {
        Stmt::VarDecl {
            name,
            type_expr,
            type_strong,
            is_var,
            init,
            ..
        } => {
            if let Some(t) = type_expr {
                walk_expr(t, cx);
            }
            if let Some(e) = init {
                walk_expr(e, cx);
            }
            cx.define_user(name.clone());
            let known = if *type_strong {
                type_expr.as_ref().and_then(type_name)
            } else if !*is_var {
                init.as_ref().and_then(|expr| expr_type_name(expr, cx))
            } else {
                None
            };
            cx.define_known_type(name, known);
        }
        Stmt::DestructDecl { pattern, init, .. } => {
            walk_expr(init, cx);
            walk_destruct_defaults(pattern, cx);
            for n in destruct_names(pattern) {
                cx.define_user(n);
            }
        }
        Stmt::FuncDecl {
            type_params,
            params,
            body,
            decorators,
            descriptors,
            return_type,
            return_wrapper,
            ..
        } => {
            for d in decorators {
                walk_expr(d, cx);
            }
            for descriptor in descriptors {
                if descriptor.name == "cancel_flag" {
                    continue;
                }
                for arg in &descriptor.args {
                    walk_expr(arg, cx);
                }
            }
            cx.push();
            bind_type_params(type_params, cx);
            for p in params {
                if let Some(pattern) = &p.pattern {
                    walk_destruct_defaults(pattern, cx);
                }
                for name in p.bound_names() {
                    cx.define_user(name);
                }
                if p.type_strong {
                    cx.define_known_type(&p.name, p.type_expr.as_ref().and_then(type_name));
                }
                if let Some(t) = &p.type_expr {
                    walk_expr(t, cx);
                }
                if let Some(d) = &p.default_expr {
                    walk_expr(d, cx);
                }
            }
            if let Some(t) = return_type {
                walk_expr(t, cx);
            }
            if let Some(t) = return_wrapper {
                walk_expr(t, cx);
            }
            walk_block(body, cx);
            cx.pop();
        }
        Stmt::FriendFuncDecl {
            params,
            body,
            return_type,
            return_wrapper,
            ..
        } => {
            cx.push();
            if let Some(ps) = params {
                for p in ps {
                    for name in p.bound_names() {
                        cx.define_user(name);
                    }
                    if p.type_strong {
                        cx.define_known_type(&p.name, p.type_expr.as_ref().and_then(type_name));
                    }
                    if let Some(t) = &p.type_expr {
                        walk_expr(t, cx);
                    }
                }
            }
            if let Some(t) = return_type {
                walk_expr(t, cx);
            }
            if let Some(t) = return_wrapper {
                walk_expr(t, cx);
            }
            if let Some(b) = body {
                walk_block(b, cx);
            }
            cx.pop();
        }
        Stmt::StructDecl {
            type_params,
            fields,
            methods,
            layout,
            ..
        } => {
            cx.push();
            bind_type_params(type_params, cx);
            if let Some(l) = layout {
                walk_expr(l, cx);
            }
            for f in fields {
                if let Some(t) = &f.type_expr {
                    walk_expr(t, cx);
                }
                if let Some(d) = &f.default_expr {
                    cx.push();
                    cx.define("self");
                    walk_expr(d, cx);
                    cx.pop();
                }
            }
            for m in methods {
                cx.push();
                cx.define("self");
                for p in &m.params {
                    for name in p.bound_names() {
                        cx.define_user(name);
                    }
                    if p.type_strong {
                        cx.define_known_type(&p.name, p.type_expr.as_ref().and_then(type_name));
                    }
                    if let Some(t) = &p.type_expr {
                        walk_expr(t, cx);
                    }
                }
                if let Some(t) = &m.return_type {
                    walk_expr(t, cx);
                }
                walk_block(&m.body, cx);
                cx.pop();
            }
            cx.pop();
        }
        Stmt::EnumDecl {
            members, methods, ..
        } => {
            for mem in members {
                if let Some(v) = &mem.value {
                    walk_expr(v, cx);
                }
            }
            for m in methods {
                cx.push();
                cx.define("self");
                for p in &m.params {
                    for name in p.bound_names() {
                        cx.define_user(name);
                    }
                    if p.type_strong {
                        cx.define_known_type(&p.name, p.type_expr.as_ref().and_then(type_name));
                    }
                }
                walk_block(&m.body, cx);
                cx.pop();
            }
        }
        Stmt::VariantDecl {
            type_params, cases, ..
        } => {
            cx.push();
            bind_type_params(type_params, cx);
            for c in cases {
                for f in &c.fields {
                    if let Some(t) = &f.type_expr {
                        walk_expr(t, cx);
                    }
                }
            }
            cx.pop();
        }
        Stmt::If {
            cond,
            then_block,
            elifs,
            else_block,
        } => {
            walk_expr(cond, cx);
            walk_block(then_block, cx);
            for (c, b) in elifs {
                walk_expr(c, cx);
                walk_block(b, cx);
            }
            if let Some(b) = else_block {
                walk_block(b, cx);
            }
        }
        Stmt::While { cond, body, .. } => {
            walk_expr(cond, cx);
            walk_block(body, cx);
        }
        Stmt::Loop { count, body, .. } => {
            if let Some(c) = count {
                walk_expr(c, cx);
            }
            walk_block(body, cx);
        }
        Stmt::For {
            items,
            body,
            else_block,
            ..
        } => {
            for it in items {
                walk_expr(&it.iterable, cx);
            }
            cx.push();
            for it in items {
                if let Some(pattern) = &it.pattern {
                    walk_destruct_defaults(pattern, cx);
                }
                for name in it.bound_names() {
                    cx.define(name);
                }
            }
            walk_block(body, cx);
            cx.pop();
            if let Some(else_block) = else_block {
                walk_block(else_block, cx);
            }
        }
        Stmt::Try {
            body,
            catches,
            else_block,
        } => {
            walk_block(body, cx);
            for c in catches {
                cx.push();
                if let CatchPattern::Bind { name, .. } = &c.pattern {
                    cx.define(name.clone());
                }
                walk_block(&c.body, cx);
                cx.pop();
            }
            if let Some(b) = else_block {
                walk_block(b, cx);
            }
        }
        Stmt::Match {
            subject,
            cases,
            else_block,
        } => {
            walk_expr(subject, cx);
            for c in cases {
                walk_pattern_exprs(&c.pattern, cx);
                cx.push();
                for n in pattern_names(&c.pattern) {
                    cx.define(n);
                }
                walk_block(&c.body, cx);
                cx.pop();
            }
            if let Some(b) = else_block {
                walk_block(b, cx);
            }
        }
        Stmt::With {
            context,
            body,
            alias,
            ..
        } => {
            walk_expr(context, cx);
            cx.push();
            if let Some(pattern) = alias {
                for name in destruct_names(pattern) {
                    cx.define(name);
                }
            }
            walk_block(body, cx);
            cx.pop();
        }
        Stmt::Return(e) | Stmt::Yield(e) => {
            if let Some(e) = e {
                walk_expr(e, cx);
            }
        }
        Stmt::YieldFrom(e) | Stmt::Throw(e) | Stmt::Expr(e) => walk_expr(e, cx),
        Stmt::Assign { target, value } => {
            walk_lvalue(target, cx);
            walk_expr(value, cx);
        }
        Stmt::DestructAssign { pattern, value } => {
            walk_expr(value, cx);
            walk_destruct_defaults(pattern, cx);
        }
        Stmt::Del(t) => walk_del_target(t, cx),
        Stmt::Block(b) | Stmt::Defer(b) => walk_block(b, cx),
        Stmt::MacroDecl { params, body, .. } => {
            cx.push();
            for p in params {
                for name in p.bound_names() {
                    cx.define_user(name);
                }
            }
            walk_block(body, cx);
            cx.pop();
        }
        Stmt::ProtocolDecl { members, .. } => {
            for member in members {
                match member {
                    crate::ast::ProtocolMember::Field { type_expr, .. } => {
                        if let Some(annotation) = type_expr {
                            walk_expr(annotation, cx);
                        }
                    }
                    crate::ast::ProtocolMember::Method {
                        params,
                        return_type,
                        ..
                    } => {
                        for param in params {
                            if let Some(annotation) = &param.type_expr {
                                walk_expr(annotation, cx);
                            }
                        }
                        if let Some(annotation) = return_type {
                            walk_expr(annotation, cx);
                        }
                    }
                }
            }
        }
        Stmt::Import { .. }
        | Stmt::Use { .. }
        | Stmt::Break(_)
        | Stmt::Continue(_)
        | Stmt::Comment { .. } => {}
    }
}

fn walk_expr(expr: &Expr, cx: &mut Cx) {
    match &expr.kind {
        ExprKind::Var(n) => {
            if !cx.is_defined(n) {
                cx.diags.push((
                    expr.loc.line,
                    expr.loc.column,
                    format!("undefined name `{n}`"),
                ));
            }
        }
        ExprKind::Member { object, field } => {
            walk_expr(object, cx);
            if let Some(path) = expr_path(object) {
                check_std_path(&path, field, expr.loc.line, expr.loc.column, cx);
            }
        }
        ExprKind::Call { callee, args } => {
            walk_expr(callee, cx);
            let splat = args.iter().any(|a| a.is_splat || a.is_kwsplat);
            for a in args {
                walk_expr(&a.value, cx);
            }
            if !splat {
                if let Some(path) = expr_path(callee) {
                    check_call_signature(&path, args, expr.loc.line, expr.loc.column, cx);
                }
            }
        }
        ExprKind::Unary { operand, .. }
        | ExprKind::Handle { operand }
        | ExprKind::Go { operand }
        | ExprKind::Snap { operand }
        | ExprKind::TryPropagate { operand }
        | ExprKind::Await { operand } => walk_expr(operand, cx),
        ExprKind::Binary { left, right, .. } => {
            walk_expr(left, cx);
            walk_expr(right, cx);
        }
        ExprKind::Index { object, index } => {
            walk_expr(object, cx);
            walk_expr(index, cx);
        }
        ExprKind::List(xs) | ExprKind::Set(xs) | ExprKind::Tuple(xs) => {
            for e in xs {
                walk_expr(e, cx);
            }
        }
        ExprKind::Dict(ents) => {
            for (k, v) in ents {
                walk_expr(k, cx);
                walk_expr(v, cx);
            }
        }
        ExprKind::IfThenElse {
            cond,
            then_expr,
            else_expr,
        } => {
            walk_expr(cond, cx);
            walk_expr(then_expr, cx);
            walk_expr(else_expr, cx);
        }
        ExprKind::DoFunc {
            params,
            body,
            return_type,
            return_wrapper,
            ..
        } => {
            cx.push();
            for p in params {
                for name in p.bound_names() {
                    cx.define_user(name);
                }
                if p.type_strong {
                    cx.define_known_type(&p.name, p.type_expr.as_ref().and_then(type_name));
                }
                if let Some(t) = &p.type_expr {
                    walk_expr(t, cx);
                }
            }
            if let Some(t) = return_type {
                walk_expr(t, cx);
            }
            if let Some(t) = return_wrapper {
                walk_expr(t, cx);
            }
            walk_block(body, cx);
            cx.pop();
        }
        ExprKind::FString(parts) => {
            for p in parts {
                match p {
                    crate::ast::FStringPart::Expr(e)
                    | crate::ast::FStringPart::Formatted { expr: e, .. } => walk_expr(e, cx),
                    crate::ast::FStringPart::Text(_) => {}
                }
            }
        }
        ExprKind::Slice {
            object,
            start,
            end,
            step,
        } => {
            walk_expr(object, cx);
            if let Some(e) = start {
                walk_expr(e, cx);
            }
            if let Some(e) = end {
                walk_expr(e, cx);
            }
            if let Some(e) = step {
                walk_expr(e, cx);
            }
        }
        ExprKind::TypeConvert { type_expr, value } => {
            walk_expr(type_expr, cx);
            walk_expr(value, cx);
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
            for it in items {
                walk_expr(&it.iterable, cx);
            }
            cx.push();
            for it in items {
                if let Some(pattern) = &it.pattern {
                    walk_destruct_defaults(pattern, cx);
                }
                for name in it.bound_names() {
                    cx.define(name);
                }
            }
            walk_expr(elem, cx);
            for g in guards {
                walk_expr(g, cx);
            }
            cx.pop();
        }
        ExprKind::DictComp {
            key,
            value,
            items,
            guards,
        } => {
            for it in items {
                walk_expr(&it.iterable, cx);
            }
            cx.push();
            for it in items {
                if let Some(pattern) = &it.pattern {
                    walk_destruct_defaults(pattern, cx);
                }
                for name in it.bound_names() {
                    cx.define(name);
                }
            }
            walk_expr(key, cx);
            walk_expr(value, cx);
            for g in guards {
                walk_expr(g, cx);
            }
            cx.pop();
        }
        ExprKind::NamedAssign { value, .. } => walk_expr(value, cx),
        ExprKind::Pipeline {
            left,
            right,
            pipe_name,
        } => {
            // 编译器把管道左值存进 `pipe_name` 这个临时绑定
            // （`codegen::emit_store_temp`），右侧的 `_` 会展开成对它的引用。
            // 语义分析必须同步声明该名字，否则 `check` 会对每个管道误报
            // `undefined name __pipe_N`，而 `run` 却正常。
            walk_expr(left, cx);
            cx.push();
            cx.define(pipe_name.clone());
            walk_expr(right, cx);
            cx.pop();
        }
        ExprKind::Match {
            subject,
            cases,
            else_block,
        } => {
            walk_expr(subject, cx);
            for c in cases {
                walk_pattern_exprs(&c.pattern, cx);
                cx.push();
                for n in pattern_names(&c.pattern) {
                    cx.define(n);
                }
                walk_block(&c.body, cx);
                cx.pop();
            }
            if let Some(b) = else_block {
                walk_block(b, cx);
            }
        }
        ExprKind::ParFor { items, body } => {
            for it in items {
                walk_expr(&it.iterable, cx);
            }
            cx.push();
            for it in items {
                if let Some(pattern) = &it.pattern {
                    walk_destruct_defaults(pattern, cx);
                }
                for name in it.bound_names() {
                    cx.define(name);
                }
            }
            walk_block(body, cx);
            cx.pop();
        }
        ExprKind::ParBlock { exprs } => {
            for e in exprs {
                walk_expr(e, cx);
            }
        }
        ExprKind::Select { cases, else_block } => {
            for c in cases {
                walk_expr(&c.event, cx);
                cx.push();
                if let Some(n) = &c.bind {
                    cx.define(n.clone());
                }
                walk_block(&c.body, cx);
                cx.pop();
            }
            if let Some(b) = else_block {
                walk_block(b, cx);
            }
        }
        ExprKind::Quote {
            hygienic_names,
            bindings,
            body,
            ..
        } => {
            for e in bindings {
                walk_expr(e, cx);
            }
            cx.push();
            for n in hygienic_names {
                cx.define(n.clone());
            }
            walk_block(body, cx);
            cx.pop();
        }
        ExprKind::MacroCall { callee, .. } => walk_expr(callee, cx),
        ExprKind::Placeholder | ExprKind::Suspend => {}
        _ => {}
    }
}

fn expr_path(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Var(n) => Some(n.clone()),
        ExprKind::Member { object, field } => Some(format!("{}.{}", expr_path(object)?, field)),
        _ => None,
    }
}

/// 校验 `base.field` 形式的 std 成员访问，未知名给出诊断。
///
/// `base` 可以是 `std`、`std.<module>`、`import std.<module>` 引入的本地名。
fn check_std_path(base: &str, field: &str, line: usize, col: usize, cx: &mut Cx) {
    if cx.is_user_bound_path(base) {
        return;
    }
    if base == "std" {
        if std_root_item(field).is_some() {
            return;
        }
        cx.diags
            .push((line, col, format!("unknown std module or export `{field}`")));
        return;
    }
    let module = match cx.std_binding(base) {
        Some(StdBinding::Module(module)) => module,
        // 导出别名上再取成员不属于 std 路径，交给普通名字检查。
        Some(StdBinding::Export { .. }) => return,
        None => match std_module(base) {
            Some(m) => m,
            None => return,
        },
    };
    if known_std_export(module, field).is_some() {
        return;
    }
    cx.diags
        .push((line, col, format!("unknown export `std.{module}.{field}`")));
}

fn bind_type_params(params: &[(String, Option<Expr>)], cx: &mut Cx) {
    for (n, bound) in params {
        cx.define(n.clone());
        if let Some(b) = bound {
            walk_expr(b, cx);
        }
    }
}

fn walk_lvalue(lv: &LValue, cx: &mut Cx) {
    match lv {
        LValue::Name(_) => {}
        LValue::Member { object, .. } => walk_expr(object, cx),
        LValue::Index { object, index } => {
            walk_expr(object, cx);
            walk_expr(index, cx);
        }
        LValue::Slice {
            object,
            start,
            end,
            step,
        } => {
            walk_expr(object, cx);
            if let Some(e) = start {
                walk_expr(e, cx);
            }
            if let Some(e) = end {
                walk_expr(e, cx);
            }
            if let Some(e) = step {
                walk_expr(e, cx);
            }
        }
    }
}

fn walk_del_target(t: &DelTarget, cx: &mut Cx) {
    match t {
        DelTarget::Name(_) => {}
        DelTarget::Member { object, .. } => walk_expr(object, cx),
        DelTarget::Index { object, index } => {
            walk_expr(object, cx);
            walk_expr(index, cx);
        }
    }
}

fn walk_pattern_exprs(p: &Pattern, cx: &mut Cx) {
    match p {
        Pattern::Destruct(pattern) => walk_destruct_defaults(pattern, cx),
        Pattern::Bind(_) | Pattern::Struct { .. } => {}
        Pattern::Value(e) => walk_expr(e, cx),
        Pattern::List(xs) | Pattern::Tuple(xs) => {
            for e in xs {
                match e {
                    PatternElem::Value(v) => walk_expr(v, cx),
                    PatternElem::Nested(n) => walk_pattern_exprs(n, cx),
                    PatternElem::Bind(_) => {}
                }
            }
        }
        Pattern::Or(ps) | Pattern::Call { args: ps, .. } => {
            for n in ps {
                walk_pattern_exprs(n, cx);
            }
        }
    }
}

fn check_call_signature(path: &str, args: &[CallArg], line: usize, col: usize, cx: &mut Cx) {
    if let Some(signature) = cx.user_signature(path).cloned() {
        check_user_call(path, args, line, col, &signature, cx);
        return;
    }
    let range = if cx.is_user_bound_path(path) {
        return;
    } else if let Some((m, e)) = cx.std_call_spec(path) {
        std_arity(m, e)
    } else {
        if BUILTIN_KEYWORDS
            .iter()
            .any(|(builtin, _, _)| *builtin == path)
        {
            for argument in args.iter().filter(|argument| argument.name.is_some()) {
                let name = argument.name.as_deref().unwrap_or_default();
                if let Some((_, _, expected)) = BUILTIN_KEYWORDS
                    .iter()
                    .find(|(builtin, keyword, _)| *builtin == path && *keyword == name)
                {
                    if let Some(actual) = expr_type_name(&argument.value, cx) {
                        if actual != *expected {
                            cx.diags.push((argument.value.loc.line, argument.value.loc.column, format!("argument `{name}` of `{path}` has type {actual}; requires {expected}")));
                        }
                    }
                } else {
                    cx.diags.push((
                        argument.value.loc.line,
                        argument.value.loc.column,
                        format!("`{path}` has no named argument `{name}`"),
                    ));
                }
            }
        }
        builtin_arity(path)
    };
    let Some((min, max)) = range else {
        return;
    };
    emit_arity(path, args.len(), min, max, line, col, &mut cx.diags);
}

fn check_user_call(
    path: &str,
    args: &[CallArg],
    line: usize,
    col: usize,
    signature: &UserSignature,
    cx: &mut Cx,
) {
    if args.iter().all(|argument| argument.name.is_none()) {
        if !signature.variadic && args.len() > signature.parameters.len() {
            let min = signature
                .parameters
                .iter()
                .filter(|parameter| parameter.required)
                .count();
            emit_arity(
                path,
                args.len(),
                min,
                Some(signature.parameters.len()),
                line,
                col,
                &mut cx.diags,
            );
        }
        for (index, parameter) in signature.parameters.iter().enumerate() {
            if parameter.required && index >= args.len() {
                cx.diags.push((
                    line,
                    col,
                    format!("`{path}` is missing required argument `{}`", parameter.name),
                ));
            }
        }
        for (argument, parameter) in args.iter().zip(&signature.parameters) {
            check_hard_argument(path, argument, parameter, cx);
        }
        return;
    }

    let mut saw_named = false;
    for argument in args {
        if argument.name.is_some() {
            saw_named = true;
        } else if saw_named {
            // The shared extra pass emits the dedicated ordering diagnostic.
            // Avoid speculative binding diagnostics after the first invalid order.
            return;
        }
    }

    let positional = args
        .iter()
        .take_while(|argument| argument.name.is_none())
        .count();
    if !signature.variadic && positional > signature.parameters.len() {
        emit_arity(
            path,
            positional,
            0,
            Some(signature.parameters.len()),
            line,
            col,
            &mut cx.diags,
        );
    }

    let mut supplied_named = HashSet::new();
    for argument in args.iter().filter(|argument| argument.name.is_some()) {
        let name = argument.name.as_deref().unwrap_or_default();
        let parameter_index = signature
            .parameters
            .iter()
            .position(|parameter| parameter.name == name);
        match parameter_index {
            Some(index) if index < positional => cx.diags.push((
                argument.value.loc.line,
                argument.value.loc.column,
                format!("`{path}` receives multiple values for argument `{name}`"),
            )),
            Some(_) => {
                supplied_named.insert(name);
                if let Some(parameter) = parameter_index.map(|index| &signature.parameters[index]) {
                    check_hard_argument(path, argument, parameter, cx);
                }
            }
            None if !signature.keyword_variadic => cx.diags.push((
                argument.value.loc.line,
                argument.value.loc.column,
                format!("`{path}` has no named argument `{name}`"),
            )),
            None => {}
        }
    }

    for (index, parameter) in signature.parameters.iter().enumerate() {
        if parameter.required
            && index >= positional
            && !supplied_named.contains(parameter.name.as_str())
        {
            cx.diags.push((
                line,
                col,
                format!("`{path}` is missing required argument `{}`", parameter.name),
            ));
        }
    }
    for (argument, parameter) in args.iter().take(positional).zip(&signature.parameters) {
        check_hard_argument(path, argument, parameter, cx);
    }
}

fn check_hard_argument(
    path: &str,
    argument: &CallArg,
    parameter: &ParameterSignature,
    cx: &mut Cx,
) {
    if argument.is_splat || argument.is_kwsplat {
        return;
    }
    let actual = expr_type_name(&argument.value, cx);
    let (Some(expected), Some(actual)) = (parameter.hard_type.as_deref(), actual.as_deref()) else {
        return;
    };
    if !types_compatible(expected, actual) {
        cx.diags.push((
            argument.value.loc.line,
            argument.value.loc.column,
            format!(
                "argument `{}` of `{path}` has type {actual}; hard parameter requires {expected}",
                parameter.name
            ),
        ));
    }
}

fn type_name(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Var(name) => Some(name.clone()),
        _ => None,
    }
}

fn literal_type_name(expr: &Expr) -> Option<&'static str> {
    match &expr.kind {
        ExprKind::Number(_) => Some("num"),
        ExprKind::String(_) | ExprKind::FString(_) => Some("text"),
        ExprKind::Bool(_) => Some("bool"),
        ExprKind::None => Some("nonetype"),
        ExprKind::Bytes(_) => Some("bytes"),
        ExprKind::List(_) => Some("list"),
        ExprKind::Dict(_) => Some("dict"),
        ExprKind::Set(_) => Some("set"),
        ExprKind::Tuple(_) => Some("tuple"),
        _ => None,
    }
}

fn expr_type_name(expr: &Expr, cx: &Cx) -> Option<String> {
    if let Some(literal) = literal_type_name(expr) {
        return Some(literal.to_string());
    }
    match &expr.kind {
        ExprKind::Var(name) => cx.known_type(name).map(str::to_string),
        ExprKind::TypeConvert { type_expr, .. } => type_name(type_expr),
        _ => None,
    }
}

fn types_compatible(expected: &str, actual: &str) -> bool {
    expected == actual
        || matches!(
            (expected, actual),
            ("none", "nonetype") | ("nonetype", "none")
        )
}

fn emit_arity(
    path: &str,
    argc: usize,
    min: usize,
    max: Option<usize>,
    line: usize,
    col: usize,
    diags: &mut Vec<Diag>,
) {
    if argc >= min && max.is_none_or(|maximum| argc <= maximum) {
        return;
    }
    let expect = match max {
        Some(mx) if mx == min => format!("{min}"),
        Some(mx) => format!("{min}..{mx}"),
        None => format!("{min}+"),
    };
    diags.push((
        line,
        col,
        format!("`{path}` expects {expect} argument(s), got {argc}"),
    ));
}

fn destruct_names(p: &DestructPattern) -> Vec<String> {
    match p {
        DestructPattern::Name(n) => vec![n.clone()],
        DestructPattern::Discard => vec![],
        DestructPattern::List(xs) | DestructPattern::Tuple(xs) => {
            xs.iter().flat_map(destruct_elem_names).collect()
        }
        DestructPattern::Dict { entries, rest } => entries
            .iter()
            .map(|entry| entry.binding.clone())
            .chain(rest.iter().cloned())
            .collect(),
    }
}

fn walk_destruct_defaults(pattern: &DestructPattern, cx: &mut Cx) {
    match pattern {
        DestructPattern::Dict { entries, .. } => {
            for entry in entries {
                if let Some(default) = &entry.default {
                    walk_expr(default, cx);
                }
            }
        }
        DestructPattern::Tuple(items) | DestructPattern::List(items) => {
            for item in items {
                if let DestructElem::Pat(pattern) = item {
                    walk_destruct_defaults(pattern, cx);
                }
            }
        }
        DestructPattern::Name(_) | DestructPattern::Discard => {}
    }
}

fn destruct_elem_names(e: &DestructElem) -> Vec<String> {
    match e {
        DestructElem::Pat(p) => destruct_names(p),
        DestructElem::Rest(n) => vec![n.clone()],
        DestructElem::RestDiscard => vec![],
    }
}

fn pattern_names(p: &Pattern) -> Vec<String> {
    match p {
        Pattern::Destruct(pattern) => pattern.bound_names(),
        Pattern::Bind(n) => vec![n.clone()],
        Pattern::Value(_) => vec![],
        Pattern::List(xs) | Pattern::Tuple(xs) => xs
            .iter()
            .flat_map(|e| match e {
                PatternElem::Bind(n) => vec![n.clone()],
                PatternElem::Nested(p) => pattern_names(p),
                PatternElem::Value(_) => vec![],
            })
            .collect(),
        Pattern::Struct { fields, .. } => fields.clone(),
        Pattern::Or(ps) => ps.iter().flat_map(pattern_names).collect(),
        Pattern::Call { args, .. } => args.iter().flat_map(pattern_names).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::Parser;

    fn diags(src: &str) -> Vec<String> {
        let program = Parser::parse(src).expect(src);
        analyze_program(&program)
            .into_iter()
            .map(|(_, _, m)| m)
            .collect()
    }

    #[test]
    fn undefined_name() {
        let d = diags("print(no_such_name)\n");
        assert!(d
            .iter()
            .any(|m| m.contains("undefined name `no_such_name`")));
    }

    #[test]
    fn known_names_ok() {
        assert!(diags("let x = 1\nprint(x)\nprint(len([1]))\n").is_empty());
        assert!(diags("func add(a, b) { a + b }\nadd(1, 2)\n").is_empty());
        assert!(diags("use std.math.{ sin }\nprint(sin(0))\n").is_empty());
        assert!(diags("std.math.sin(0)\n").is_empty());
        assert!(diags("print(__package__)\n").is_empty());
    }

    #[test]
    fn unknown_std_export() {
        let d = diags("std.math.nope_fn\n");
        assert!(d.iter().any(|m| m.contains("unknown export")));
        let d = diags("std.not_a_module\n");
        assert!(d.iter().any(|m| m.contains("unknown std")));
    }

    #[test]
    fn arity_builtin_and_std() {
        let d = diags("len()\n");
        assert!(d.iter().any(|m| m.contains("expects")));
        let d = diags("std.math.sin()\n");
        assert!(d.iter().any(|m| m.contains("expects")));
        assert!(
            diags("std.http.serve(80, handler, \"0.0.0.0\")\nfunc handler(req) { req }\n")
                .is_empty()
        );
    }

    #[test]
    fn arity_user_functions_with_defaults_and_variadics() {
        let fixed = diags("func add(a, b = 1) { return a + b }\nadd()\nadd(1, 2, 3)\n");
        assert!(
            fixed
                .iter()
                .any(|message| message.contains("missing required argument `a`")),
            "{fixed:?}"
        );
        assert!(
            fixed
                .iter()
                .any(|message| message.contains("`add` expects")),
            "{fixed:?}"
        );

        let variadic =
            diags("func collect(first, *rest) { return first }\ncollect()\ncollect(1, 2, 3)\n");
        assert!(
            variadic
                .iter()
                .any(|message| message.contains("missing required argument `first`")),
            "{variadic:?}"
        );
    }

    #[test]
    fn local_shadowing_does_not_disable_outer_builtin_arity() {
        let diagnostics = diags("func f() { let len = 1 }\nlen()\n");
        assert!(
            diagnostics
                .iter()
                .any(|message| message.contains("`len` expects 1 argument(s), got 0")),
            "{diagnostics:?}"
        );

        let shadowed = diags("let len = 1\nlen()\n");
        assert!(
            !shadowed
                .iter()
                .any(|message| message.contains("`len` expects")),
            "{shadowed:?}"
        );
    }

    #[test]
    fn user_named_arguments_follow_the_declared_signature() {
        let missing = diags("func f(a, b = 2) { return a }\nf(b = 3)\n");
        assert!(
            missing
                .iter()
                .any(|message| message.contains("missing required argument `a`")),
            "{missing:?}"
        );

        let duplicate = diags("func f(a) { return a }\nf(1, a = 2)\n");
        assert!(
            duplicate
                .iter()
                .any(|message| message.contains("multiple values for argument `a`")),
            "{duplicate:?}"
        );

        let unknown = diags("func f(a) { return a }\nf(other = 1)\n");
        assert!(
            unknown
                .iter()
                .any(|message| message.contains("no named argument `other`")),
            "{unknown:?}"
        );

        let keyword_variadic =
            diags("func f(a, **options) { return a }\nf(1, 2)\nf(1, other = 2)\n");
        assert_eq!(
            keyword_variadic
                .iter()
                .filter(|message| message.contains("`f` expects"))
                .count(),
            1,
            "{keyword_variadic:?}"
        );
    }

    #[test]
    fn std_aliases_obey_lexical_scope_and_shadowing() {
        let leaked =
            diags("func setup() { import std.math as private_math }\nprivate_math.sin()\n");
        assert!(
            leaked
                .iter()
                .any(|message| message.contains("undefined name `private_math`")),
            "{leaked:?}"
        );
        assert!(
            !leaked.iter().any(|message| message.contains("expects")),
            "{leaked:?}"
        );

        let shadowed =
            diags("import std.math as math\nfunc f() { let math = 1\nmath.not_an_export() }\n");
        assert!(
            !shadowed
                .iter()
                .any(|message| message.contains("unknown export")),
            "{shadowed:?}"
        );
    }
}
