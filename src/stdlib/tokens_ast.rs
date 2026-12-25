//! `std.tokens` / `std.ast` / `std.variants` 装配胶水。

use crate::Result;
use crate::runtime_ast;
use crate::shared::Shared;
use crate::value::{ModuleObject, Value};
use crate::vm::Vm;

use super::{builtin, expect_arity, expect_function, expect_text, submodule};

fn ast_parse(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let source = expect_text("parse", args, 0)?;
    Ok(runtime_ast::parse_to_ast(&source)?.into_value())
}

fn ast_clone_export(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    runtime_ast::with_arity1("ast_clone", args, runtime_ast::clone_ast_value)
}

macro_rules! ast_export_natural2 {
    ($(($name:ident, $api:literal, $compose:path)),+ $(,)?) => {
        $(
            fn $name(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
                runtime_ast::with_arity2($api, args, $compose)
            }
        )+
    };
}

ast_export_natural2! {
    (ast_type_convert_export, "ast_type_convert", runtime_ast::compose_ast_type_convert),
    (ast_call_export, "ast_call", runtime_ast::compose_ast_func_call),
    (ast_macro_call_export, "ast_macro_call", runtime_ast::compose_ast_macro_call),
    (ast_vec_push_export, "ast_vec_push", runtime_ast::ast_vec_push),
    (ast_vec_extend_export, "ast_vec_extend", runtime_ast::ast_vec_extend),
}

fn ast_unparse(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("unparse", args, 1)?;
    let node = runtime_ast::value_as_ast(&args[0])?;
    Ok(Value::Text(runtime_ast::ast_to_source(&node)))
}

fn ast_walk(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("walk", args, 2)?;
    let node = runtime_ast::value_as_ast(&args[0])?;
    let visitor = expect_function("walk", args, 1)?;
    runtime_ast::walk_ast_nodes(&node, &mut |n| {
        let _ = vm.call_user_function(visitor.clone(), vec![n.clone().into_value()])?;
        Ok(())
    })?;
    Ok(Value::None)
}

/// `std.ast`：AST 构造、遍历与 parse/unparse。
pub(super) fn build_tokens_module() -> Shared<ModuleObject> {
    use crate::runtime::tokens_api as t;
    submodule(
        "tokens",
        &[
            ("ident", builtin(t::ident)),
            ("keyword", builtin(t::keyword)),
            ("num", builtin(t::num)),
            ("text", builtin(t::text)),
            ("op", builtin(t::op)),
            ("punct", builtin(t::punct)),
            ("newline", builtin(t::newline)),
            ("kind", builtin(t::kind)),
            ("value", builtin(t::value)),
            ("line", builtin(t::line)),
            ("column", builtin(t::column)),
            ("is_ident", builtin(t::is_ident)),
            ("is_keyword", builtin(t::is_keyword)),
            ("is_literal", builtin(t::is_literal)),
            ("is_op", builtin(t::is_op)),
            ("is_punct", builtin(t::is_punct)),
            ("is_newline", builtin(t::is_newline)),
            ("split_commas", builtin(t::split_commas)),
            ("split_by", builtin(t::split_by)),
            ("group_brackets", builtin(t::group_brackets)),
            ("find", builtin(t::find)),
            ("trim", builtin(t::trim)),
            ("concat", builtin(t::concat)),
            ("lex", builtin(t::lex)),
            ("parse", builtin(t::parse)),
            ("unparse", builtin(t::unparse)),
            ("len", builtin(t::len)),
            ("get", builtin(t::get)),
        ],
    )
}

pub(super) fn build_ast_module() -> Shared<ModuleObject> {
    submodule(
        "ast",
        &[
            ("parse", builtin(ast_parse)),
            ("ast_clone", builtin(ast_clone_export)),
            ("ast_type_convert", builtin(ast_type_convert_export)),
            ("ast_call", builtin(ast_call_export)),
            ("ast_macro_call", builtin(ast_macro_call_export)),
            ("ast_vec_push", builtin(ast_vec_push_export)),
            ("ast_vec_extend", builtin(ast_vec_extend_export)),
            ("unparse", builtin(ast_unparse)),
            ("walk", builtin(ast_walk)),
        ],
    )
}

/// `std.variants`：内置 Result / Option / Either 类型句柄。
pub(super) fn build_variants_module() -> Shared<ModuleObject> {
    submodule(
        "variants",
        &[
            ("Result", Value::type_ref("std.variants.Result")),
            ("Option", Value::type_ref("std.variants.Option")),
            ("Either", Value::type_ref("std.variants.Either")),
        ],
    )
}
