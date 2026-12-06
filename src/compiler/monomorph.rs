//! 泛型函数单态化：在 AST 中替换类型参数。

use std::collections::HashMap;

use crate::ast::{Block, CallArg, Expr, ExprKind, FuncParam};
use crate::frontend::visit::{self, VisitMut};
use crate::types::{static_type_value_from_expr, type_value_display, type_values_equal};
use crate::value::Value;

pub fn type_args_from_index_expr(index: &Expr) -> Result<Vec<Value>, String> {
    match &index.kind {
        ExprKind::List(elems) => elems
            .iter()
            .map(|e| {
                static_type_value_from_expr(e)
                    .ok_or_else(|| "expected type name in generic index".to_string())
            })
            .collect(),
        _ => static_type_value_from_expr(index)
            .map(|v| vec![v])
            .ok_or_else(|| "expected type name in generic index".into()),
    }
}

pub fn infer_type_args_from_call_args(
    template: &crate::opcode::GenericFunctionTemplate,
    args: &[CallArg],
) -> Result<Vec<Value>, String> {
    infer_type_args_from_arg_exprs(
        &template.name,
        &template.type_params,
        &template.params,
        args,
        |e| infer_type_from_expr(e, "x"),
    )
}

pub fn infer_type_args_from_arg_exprs(
    func_name: &str,
    type_params: &[(String, Option<Expr>)],
    params: &[FuncParam],
    args: &[CallArg],
    infer_arg: impl Fn(&Expr) -> Option<Value>,
) -> Result<Vec<Value>, String> {
    let mut inferred: HashMap<String, Value> = HashMap::new();
    for (param, arg) in params.iter().zip(args.iter()) {
        let Some(ty_expr) = &param.type_expr else {
            continue;
        };
        let Some(tp) = type_param_in_annotation(ty_expr, type_params) else {
            continue;
        };
        let Some(ty) = infer_arg(&arg.value) else {
            continue;
        };
        if let Some(prev) = inferred.get(&tp) {
            if !type_values_equal(prev, &ty) {
                return Err(format!(
                    "conflicting inferences for type parameter `{tp}` at call to `{func_name}`: {} vs {}",
                    type_value_display(prev),
                    type_value_display(&ty)
                ));
            }
        } else {
            inferred.insert(tp, ty);
        }
    }
    if inferred.is_empty() && type_params.len() == 1 && !args.is_empty() {
        if let Some(ty) = infer_arg(&args[0].value) {
            inferred.insert(type_params[0].0.clone(), ty);
        }
    }
    let mut out = Vec::with_capacity(type_params.len());
    for (name, _) in type_params {
        match inferred.get(name) {
            Some(v) => out.push(v.clone()),
            None => {
                return Err(format!(
                    "cannot infer {} type parameter(s) for `{func_name}`; use {func_name}[...](...)",
                    type_params.len()
                ));
            }
        }
    }
    Ok(out)
}

fn type_param_in_annotation(expr: &Expr, type_params: &[(String, Option<Expr>)]) -> Option<String> {
    match &expr.kind {
        ExprKind::Var(name) if type_params.iter().any(|(p, _)| p == name) => Some(name.clone()),
        _ => None,
    }
}

#[must_use]
pub fn infer_type_from_expr(expr: &Expr, param_name: &str) -> Option<Value> {
    match &expr.kind {
        ExprKind::Number(_) => Some(Value::type_ref("num")),
        ExprKind::String(_) | ExprKind::FString(_) => Some(Value::type_ref("text")),
        ExprKind::Bool(_) => Some(Value::type_ref("bool")),
        ExprKind::None => Some(Value::type_ref("nonetype")),
        ExprKind::List(_) | ExprKind::ListComp { .. } => Some(Value::type_ref("list")),
        ExprKind::Dict(_) | ExprKind::DictComp { .. } => Some(Value::type_ref("dict")),
        ExprKind::Set(_) | ExprKind::SetComp { .. } => Some(Value::type_ref("set")),
        ExprKind::Tuple(_) => Some(Value::type_ref("tuple")),
        ExprKind::Bytes(_) => Some(Value::type_ref("bytes")),
        ExprKind::Unary { op, operand } => match op {
            crate::ast::UnaryOp::Not | crate::ast::UnaryOp::TruthyNot => {
                Some(Value::type_ref("bool"))
            }
            crate::ast::UnaryOp::Neg | crate::ast::UnaryOp::Invert => {
                infer_type_from_expr(operand, param_name).or_else(|| Some(Value::type_ref("num")))
            }
        },
        ExprKind::Binary { op, left, right } => match op {
            crate::ast::BinaryOp::Eq
            | crate::ast::BinaryOp::Ne
            | crate::ast::BinaryOp::Lt
            | crate::ast::BinaryOp::Le
            | crate::ast::BinaryOp::Gt
            | crate::ast::BinaryOp::Ge
            | crate::ast::BinaryOp::In
            | crate::ast::BinaryOp::Is
            | crate::ast::BinaryOp::IsNot
            | crate::ast::BinaryOp::And
            | crate::ast::BinaryOp::Or => Some(Value::type_ref("bool")),
            _ => {
                let l = infer_type_from_expr(left, param_name);
                let r = infer_type_from_expr(right, param_name);
                match (l, r) {
                    (Some(a), Some(b)) if type_values_equal(&a, &b) => Some(a),
                    (Some(a), None) | (None, Some(a)) => Some(a),
                    _ => None,
                }
            }
        },
        ExprKind::IfThenElse {
            then_expr,
            else_expr,
            ..
        } => {
            let t = infer_type_from_expr(then_expr, param_name)?;
            let e = infer_type_from_expr(else_expr, param_name)?;
            if type_values_equal(&t, &e) {
                Some(t)
            } else {
                None
            }
        }
        ExprKind::Var(name) if name == param_name => None,
        ExprKind::Var(_) => None,
        _ => None,
    }
}

pub use crate::types::substitute_type_annotation as substitute_type_expr;
pub use crate::types::substitute_type_value;

/// Only replacement semantics live here; syntax traversal is shared with
/// hygiene and runtime AST walking, including macro arguments and defer.
struct TypeNames<'a>(&'a HashMap<String, String>);

impl VisitMut for TypeNames<'_> {
    fn expr(&mut self, expr: &mut Expr) {
        if let ExprKind::Member { object, field } = &expr.kind {
            if field == "__name__" {
                if let ExprKind::Var(name) = &object.kind {
                    if let Some(replacement) = self.0.get(name) {
                        expr.kind = ExprKind::String(replacement.clone());
                        return;
                    }
                }
            }
        }
        if let ExprKind::Var(name) = &mut expr.kind {
            if let Some(replacement) = self.0.get(name) {
                name.clone_from(replacement);
            }
            return;
        }
        visit::walk_expr(self, expr);
    }
}

#[must_use]
pub fn substitute_func_param(
    param: &FuncParam,
    subs: &HashMap<String, Value>,
    type_names: &HashMap<String, String>,
) -> FuncParam {
    let mut result = param.clone();
    visit::params(
        &mut TypeNames(type_names),
        std::slice::from_mut(&mut result),
    );
    result.type_expr = param
        .type_expr
        .as_ref()
        .map(|ty| substitute_type_expr(ty, subs));
    result
}

#[must_use]
pub fn substitute_block(block: &Block, type_names: &HashMap<String, String>) -> Block {
    let mut result = block.clone();
    visit::block(&mut TypeNames(type_names), &mut result);
    result
}

#[must_use]
pub fn substitute_expr(expr: &Expr, type_names: &HashMap<String, String>) -> Expr {
    let mut result = expr.clone();
    TypeNames(type_names).expr(&mut result);
    result
}

#[must_use]
pub fn type_name_map(
    type_params: &[(String, Option<Expr>)],
    type_args: &[Value],
) -> HashMap<String, String> {
    type_params
        .iter()
        .zip(type_args.iter())
        .map(|((name, _), arg)| (name.clone(), type_value_display(arg)))
        .collect()
}

#[must_use]
pub fn type_substitution_map(
    type_params: &[(String, Option<Expr>)],
    type_args: &[Value],
) -> HashMap<String, Value> {
    type_params
        .iter()
        .zip(type_args.iter())
        .map(|((name, _), arg)| (name.clone(), arg.clone()))
        .collect()
}
