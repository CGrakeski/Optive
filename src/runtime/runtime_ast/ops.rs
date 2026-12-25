//! 一元/二元运算符的文本映射与反向解析。

use crate::Result;
use crate::ast::{BinaryOp, UnaryOp};
use crate::error::RuntimeError;

/// 一元/二元运算符的文本映射只在此处维护；AST 反射与反向解析共用。
const UNARY_OPS: &[(UnaryOp, &str)] = &[
    (UnaryOp::Neg, "-"),
    (UnaryOp::Not, "not"),
    (UnaryOp::TruthyNot, "!"),
    (UnaryOp::Invert, "~"),
];

const BINARY_OPS: &[(BinaryOp, &str)] = &[
    (BinaryOp::Add, "+"),
    (BinaryOp::Sub, "-"),
    (BinaryOp::Mul, "*"),
    (BinaryOp::Div, "/"),
    (BinaryOp::Mod, "%"),
    (BinaryOp::Pow, "**"),
    (BinaryOp::BitAnd, "&"),
    (BinaryOp::BitOr, "|"),
    (BinaryOp::BitXor, "^"),
    (BinaryOp::LShift, "<<"),
    (BinaryOp::RShift, ">>"),
    (BinaryOp::Eq, "=="),
    (BinaryOp::Ne, "!="),
    (BinaryOp::Lt, "<"),
    (BinaryOp::Le, "<="),
    (BinaryOp::Gt, ">"),
    (BinaryOp::Ge, ">="),
    (BinaryOp::In, "in"),
    (BinaryOp::Is, "is"),
    (BinaryOp::IsNot, "is not"),
    (BinaryOp::And, "and"),
    (BinaryOp::Or, "or"),
];

pub(super) fn unary_op_text(op: UnaryOp) -> &'static str {
    UNARY_OPS
        .iter()
        .find_map(|(candidate, text)| (*candidate == op).then_some(*text))
        .expect("every unary operator is tabulated")
}

pub(super) fn binary_op_text(op: BinaryOp) -> &'static str {
    BINARY_OPS
        .iter()
        .find_map(|(candidate, text)| (*candidate == op).then_some(*text))
        .expect("every binary operator is tabulated")
}

pub(super) fn parse_unary_op(text: &str) -> Result<UnaryOp> {
    UNARY_OPS
        .iter()
        .find_map(|(op, symbol)| (*symbol == text).then_some(*op))
        .ok_or_else(|| RuntimeError::msg(format!("unknown unary op: {text}")))
}

pub(super) fn parse_binary_op(text: &str) -> Result<BinaryOp> {
    BINARY_OPS
        .iter()
        .find_map(|(op, symbol)| (*symbol == text).then_some(*op))
        .ok_or_else(|| RuntimeError::msg(format!("unknown binary op: {text}")))
}
