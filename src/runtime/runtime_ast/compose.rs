//! AST 反射构造器与组合 API：`with_arity*`、`compose_ast_*`、`ast_struct` 与槽位访问。

use std::sync::Arc;

use crate::Result;
use crate::ast::Expr;
use crate::error::RuntimeError;
use crate::shared::Shared;
use crate::value::{FieldTypeInfo, StructDef, StructInstance, Value};
use crate::vm::Vm;

use super::convert::value_as_ast;
use super::{AstCallArg, AstNodeKind, RuntimeAstNode, annotation_to_kind, default_node};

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
            )));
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
