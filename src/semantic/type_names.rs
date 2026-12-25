//! 静态语义共用的类型名判定：硬类型注解、字面量类型与兼容性。
//!
//! `mod.rs` 的硬类型检查与 `names.rs` 的实参/已知类型检查必须使用同一套
//! 规则，避免两处诊断漂移。

use crate::ast::{Expr, ExprKind};

pub(super) fn type_ann_name(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Var(name) => Some(name.clone()),
        _ => None,
    }
}

pub(super) fn literal_type_name(expr: &Expr) -> Option<&'static str> {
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

pub(super) fn types_compatible(expected: &str, actual: &str) -> bool {
    expected == actual
        || matches!(
            (expected, actual),
            ("none", "nonetype") | ("nonetype", "none")
        )
}
