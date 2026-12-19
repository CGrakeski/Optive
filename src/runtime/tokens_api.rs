//! `std.tokens`（规格 §5）：token 运行时 API。
//! token 以 `Value::Token(Arc<Token>)` 表示；token 串为 `list[token]`。

use crate::error::RuntimeError;
use crate::frontend::token::{keyword_or_ident, Token, TokenKind};
use crate::value::{Num, Value};
use std::sync::Arc;

type R<T> = Result<T, RuntimeError>;

fn err(msg: impl Into<String>) -> RuntimeError {
    RuntimeError::type_err(msg.into())
}

/// 取 `list[token]` 实参；类型不符报 `E_EVAL_TYPE` 风格消息。
pub fn expect_tokens(api: &str, v: &Value) -> R<Vec<Arc<Token>>> {
    match v {
        Value::List(list) => list
            .borrow()
            .iter()
            .map(|t| match t {
                Value::Token(t) => Ok(t.clone()),
                other => Err(err(format!(
                    "std.tokens.{api}: 需要 list[token]，收到含 {} 的列表",
                    other.type_name()
                ))),
            })
            .collect(),
        other => Err(err(format!(
            "std.tokens.{api}: 需要 list[token]，收到 {}",
            other.type_name()
        ))),
    }
}

fn expect_one<'a>(api: &str, args: &'a [Value]) -> R<&'a Value> {
    if args.len() != 1 {
        return Err(err(format!("std.tokens.{api}: 需要 1 个实参")));
    }
    Ok(&args[0])
}

fn expect_two<'a>(api: &str, args: &'a [Value]) -> R<(&'a Value, &'a Value)> {
    if args.len() != 2 {
        return Err(err(format!("std.tokens.{api}: 需要 2 个实参")));
    }
    Ok((&args[0], &args[1]))
}

fn expect_text(api: &str, v: &Value) -> R<String> {
    match v {
        Value::Text(s) => Ok(s.clone()),
        other => Err(err(format!(
            "std.tokens.{api}: 需要 text，收到 {}",
            other.type_name()
        ))),
    }
}

fn expect_index(api: &str, v: &Value) -> R<i64> {
    match v {
        Value::Num(n) => n.to_f64_checked().map(|f| f as i64).map_err(|_| {
            err(format!(
                "std.tokens.{api}: 需要 num，收到 {}",
                v.type_name()
            ))
        }),
        other => Err(err(format!(
            "std.tokens.{api}: 需要 num，收到 {}",
            other.type_name()
        ))),
    }
}

fn gen_token(kind: TokenKind, value: impl Into<String>) -> Value {
    Value::Token(Arc::new(Token::new(kind, value.into(), 0, 0)))
}

pub fn ident(vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    let _ = vm;
    expect_one("ident", args)?;
    let name = expect_text("ident", &args[0])?;
    if name.is_empty()
        || !name
            .chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || c == '_')
        || !name.chars().all(|c| c.is_alphanumeric() || c == '_')
        || keyword_or_ident(&name) != TokenKind::Identifier
    {
        return Err(err(format!("std.tokens.ident: 非法标识符 `{name}`")));
    }
    Ok(gen_token(TokenKind::Identifier, name))
}

pub fn keyword(vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    let _ = vm;
    expect_one("keyword", args)?;
    let name = expect_text("keyword", &args[0])?;
    let kind = keyword_or_ident(&name);
    if kind == TokenKind::Identifier {
        return Err(err(format!("std.tokens.keyword: 非法关键字 `{name}`")));
    }
    Ok(gen_token(kind, name))
}

pub fn num(vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    let _ = vm;
    expect_one("num", args)?;
    let n = match &args[0] {
        Value::Num(n) => n,
        other => {
            return Err(err(format!(
                "std.tokens.num: 需要 num，收到 {}",
                other.type_name()
            )))
        }
    };
    Ok(gen_token(TokenKind::NumLiteral, format!("{n}")))
}

pub fn text(vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    let _ = vm;
    expect_one("text", args)?;
    let s = expect_text("text", &args[0])?;
    Ok(gen_token(TokenKind::StringLiteral, s))
}

fn lex_single(api: &str, symbol: &str) -> R<Token> {
    let toks = crate::parser::Parser::lex(symbol)
        .map_err(|e| err(format!("std.tokens.{api}: 非法符号 `{symbol}`：{e}")))?
        .into_iter()
        .filter(|t| !matches!(t.kind, TokenKind::End))
        .collect::<Vec<_>>();
    if toks.len() != 1 || toks[0].value != symbol {
        return Err(err(format!("std.tokens.{api}: 非法符号 `{symbol}`")));
    }
    Ok(toks.into_iter().next().unwrap())
}

pub fn op(vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    let _ = vm;
    expect_one("op", args)?;
    let symbol = expect_text("op", &args[0])?;
    let t = lex_single("op", &symbol)?;
    if !is_op_kind(t.kind) {
        return Err(err(format!("std.tokens.op: 非法运算符 `{symbol}`")));
    }
    Ok(Value::Token(Arc::new(t)))
}

pub fn punct(vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    let _ = vm;
    expect_one("punct", args)?;
    let symbol = expect_text("punct", &args[0])?;
    let t = lex_single("punct", &symbol)?;
    if !is_punct_kind(t.kind) {
        return Err(err(format!("std.tokens.punct: 非法标点 `{symbol}`")));
    }
    Ok(Value::Token(Arc::new(t)))
}

pub fn newline(vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    let _ = vm;
    if !args.is_empty() {
        return Err(err("std.tokens.newline: 不需要实参"));
    }
    Ok(gen_token(TokenKind::Newline, "\n"))
}

fn is_op_kind(k: TokenKind) -> bool {
    matches!(
        k,
        TokenKind::Plus
            | TokenKind::Minus
            | TokenKind::Star
            | TokenKind::StarStar
            | TokenKind::Slash
            | TokenKind::Percent
            | TokenKind::Ampersand
            | TokenKind::Caret
            | TokenKind::Tilde
            | TokenKind::Bang
            | TokenKind::Question
            | TokenKind::EqEq
            | TokenKind::Ne
            | TokenKind::Lt
            | TokenKind::Gt
            | TokenKind::Le
            | TokenKind::Ge
            | TokenKind::LtLt
            | TokenKind::GtGt
            | TokenKind::ColonEq
            | TokenKind::ColonColon
            | TokenKind::Arrow
            | TokenKind::FatArrow
            | TokenKind::Pipe
            | TokenKind::Bar
            | TokenKind::Ellipsis
    )
}

fn is_punct_kind(k: TokenKind) -> bool {
    matches!(
        k,
        TokenKind::Comma
            | TokenKind::Dot
            | TokenKind::Colon
            | TokenKind::Assign
            | TokenKind::LParen
            | TokenKind::RParen
            | TokenKind::LBrace
            | TokenKind::RBrace
            | TokenKind::LBracket
            | TokenKind::RBracket
            | TokenKind::Hash
    )
}

fn expect_token(api: &str, v: &Value) -> R<Token> {
    match v {
        Value::Token(t) => Ok((**t).clone()),
        other => Err(err(format!(
            "std.tokens.{api}: 需要 token，收到 {}",
            other.type_name()
        ))),
    }
}

pub fn kind(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    expect_one("kind", args)?;
    let t = expect_token("kind", &args[0])?;
    Ok(Value::Text(kind_name(t.kind).into()))
}

fn single<'a>(toks: &'a [Arc<Token>], api: &str) -> R<&'a Token> {
    if toks.len() != 1 {
        return Err(err(format!("std.tokens.{api}: 需要 1 个 token")));
    }
    Ok(&toks[0])
}

pub fn kind_name(k: TokenKind) -> &'static str {
    match k {
        TokenKind::Identifier => "ident",
        TokenKind::NumLiteral => "num",
        TokenKind::StringLiteral => "text",
        TokenKind::FStringLiteral => "fstring",
        TokenKind::BytesLiteral => "bytes",
        TokenKind::Newline => "newline",
        TokenKind::LineComment | TokenKind::BlockComment => "comment",
        TokenKind::End => "end",
        TokenKind::Mismatch => "mismatch",
        TokenKind::Placeholder | TokenKind::Ellipsis | TokenKind::Hash => "punct",
        k if is_op_kind(k) => "op",
        k if is_punct_kind(k) => "punct",
        _ => "keyword",
    }
}

pub fn value(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    expect_one("value", args)?;
    Ok(Value::Text(expect_token("value", &args[0])?.value))
}

pub fn line(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    expect_one("line", args)?;
    Ok(Value::Num(Num::small(
        expect_token("line", &args[0])?.line as i64,
    )))
}

pub fn column(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    expect_one("column", args)?;
    Ok(Value::Num(Num::small(
        expect_token("column", &args[0])?.column as i64,
    )))
}

fn is_pred(args: &[Value], api: &str, f: impl Fn(TokenKind) -> bool) -> R<Value> {
    expect_one(api, args)?;
    Ok(Value::Bool(f(expect_token(api, &args[0])?.kind)))
}

pub fn is_ident(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    is_pred(args, "is_ident", |k| k == TokenKind::Identifier)
}
pub fn is_keyword(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    is_pred(args, "is_keyword", |k| {
        !matches!(k, TokenKind::Identifier)
            && !is_op_kind(k)
            && !is_punct_kind(k)
            && !matches!(
                k,
                TokenKind::NumLiteral
                    | TokenKind::StringLiteral
                    | TokenKind::FStringLiteral
                    | TokenKind::BytesLiteral
                    | TokenKind::Newline
                    | TokenKind::LineComment
                    | TokenKind::BlockComment
                    | TokenKind::End
                    | TokenKind::Mismatch
            )
    })
}
pub fn is_literal(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    is_pred(args, "is_literal", |k| {
        matches!(
            k,
            TokenKind::NumLiteral
                | TokenKind::StringLiteral
                | TokenKind::FStringLiteral
                | TokenKind::BytesLiteral
        )
    })
}
pub fn is_op(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    is_pred(args, "is_op", is_op_kind)
}
pub fn is_punct(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    is_pred(args, "is_punct", is_punct_kind)
}
pub fn is_newline(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    is_pred(args, "is_newline", |k| k == TokenKind::Newline)
}

/// 按顶层逗号切分（忽略 `()`/`[]`/`{}` 内部逗号）；空段保留为空列表。
pub fn split_commas(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    expect_one("split_commas", args)?;
    let toks = expect_tokens("split_commas", &args[0])?;
    let mut out: Vec<Value> = Vec::new();
    let mut cur: Vec<Value> = Vec::new();
    let mut depth = 0usize;
    for t in &toks {
        match t.kind {
            TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => {
                depth += 1;
                cur.push(Value::Token(t.clone()));
            }
            TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                depth = depth.saturating_sub(1);
                cur.push(Value::Token(t.clone()));
            }
            TokenKind::Comma if depth == 0 => {
                out.push(Value::List(crate::shared::Shared::new(std::mem::take(
                    &mut cur,
                ))));
            }
            _ => cur.push(Value::Token(t.clone())),
        }
    }
    out.push(Value::List(crate::shared::Shared::new(cur)));
    Ok(Value::List(crate::shared::Shared::new(out)))
}

pub fn split_by(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    let (a, b) = expect_two("split_by", args)?;
    let toks = expect_tokens("split_by", a)?;
    let sep = expect_tokens("split_by", b)?;
    if sep.len() != 1 {
        return Err(err("std.tokens.split_by: 分隔符必须是单个 token"));
    }
    let sep = &sep[0];
    let mut out: Vec<Value> = Vec::new();
    let mut cur: Vec<Value> = Vec::new();
    for t in &toks {
        if t.kind == sep.kind && t.value == sep.value {
            out.push(Value::List(crate::shared::Shared::new(std::mem::take(
                &mut cur,
            ))));
        } else {
            cur.push(Value::Token(t.clone()));
        }
    }
    out.push(Value::List(crate::shared::Shared::new(cur)));
    Ok(Value::List(crate::shared::Shared::new(out)))
}

pub fn group_brackets(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    expect_one("group_brackets", args)?;
    let toks = expect_tokens("group_brackets", &args[0])?;
    let mut out: Vec<Value> = Vec::new();
    let mut cur: Vec<Value> = Vec::new();
    let mut depth = 0usize;
    for t in &toks {
        match t.kind {
            TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => {
                depth += 1;
                cur.push(Value::Token(t.clone()));
            }
            TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                if depth == 0 {
                    return Err(err("std.tokens.group_brackets: 括号不配平"));
                }
                depth -= 1;
                cur.push(Value::Token(t.clone()));
                if depth == 0 {
                    out.push(Value::List(crate::shared::Shared::new(std::mem::take(
                        &mut cur,
                    ))));
                }
            }
            _ => {
                if depth == 0 {
                    out.push(Value::List(crate::shared::Shared::new(vec![Value::Token(
                        t.clone(),
                    )])));
                } else {
                    cur.push(Value::Token(t.clone()));
                }
            }
        }
    }
    if depth != 0 {
        return Err(err("std.tokens.group_brackets: 括号不配平"));
    }
    Ok(Value::List(crate::shared::Shared::new(out)))
}

pub fn find(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    let (a, b) = expect_two("find", args)?;
    let toks = expect_tokens("find", a)?;
    let needle = expect_tokens("find", b)?;
    let n = single(&needle, "find")?;
    for (i, t) in toks.iter().enumerate() {
        if t.kind == n.kind && t.value == n.value {
            return Ok(Value::Num(Num::small(i as i64)));
        }
    }
    Ok(Value::Num(Num::Small(-1)))
}

pub fn trim(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    expect_one("trim", args)?;
    let toks = expect_tokens("trim", &args[0])?;
    let is_noise = |t: &Token| {
        matches!(
            t.kind,
            TokenKind::Newline | TokenKind::LineComment | TokenKind::BlockComment
        )
    };
    let mut start = 0usize;
    let mut end = toks.len();
    while start < end && is_noise(&toks[start]) {
        start += 1;
    }
    while end > start && is_noise(&toks[end - 1]) {
        end -= 1;
    }
    let out: Vec<Value> = toks[start..end]
        .iter()
        .map(|t| Value::Token(t.clone()))
        .collect();
    Ok(Value::List(crate::shared::Shared::new(out)))
}

pub fn concat(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    let (a, b) = expect_two("concat", args)?;
    let mut toks = expect_tokens("concat", a)?;
    toks.extend(expect_tokens("concat", b)?);
    Ok(Value::List(crate::shared::Shared::new(
        toks.into_iter().map(Value::Token).collect(),
    )))
}

pub fn lex(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    expect_one("lex", args)?;
    let source = expect_text("lex", &args[0])?;
    let toks =
        crate::parser::Parser::lex(&source).map_err(|e| err(format!("std.tokens.lex: {e}")))?;
    Ok(Value::List(crate::shared::Shared::new(
        toks.into_iter()
            .filter(|t| !matches!(t.kind, TokenKind::End))
            .map(|t| Value::Token(Arc::new(t)))
            .collect(),
    )))
}

/// token 串 → AST（用主 parser）。多语句 → 块 AST。
pub fn parse(vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    let _ = vm;
    expect_one("parse", args)?;
    let toks = expect_tokens("parse", &args[0])?;
    let owned: Vec<Token> = toks.iter().map(|t| (**t).clone()).collect();
    let program = crate::parser::Parser::parse_tokens(owned)
        .map_err(|e| err(format!("std.tokens.parse: {e}")))?;
    // 单表达式片段直接返回表达式 AST，便于宏内反射（ast_struct 等）。
    let node = if program.stmts.len() == 1 {
        match &program.stmts[0].stmt {
            crate::ast::Stmt::Expr(e) => crate::runtime_ast::ast_from_expr(e),
            _ => crate::runtime_ast::ast_from_block(&program.stmts),
        }
    } else {
        crate::runtime_ast::ast_from_block(&program.stmts)
    };
    Ok(node.into_value())
}

pub fn unparse(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    expect_one("unparse", args)?;
    let toks = expect_tokens("unparse", &args[0])?;
    let mut out = String::new();
    let mut prev_punct = true;
    for t in &toks {
        let is_punct = is_punct_kind(t.kind)
            || matches!(
                t.kind,
                TokenKind::Dot | TokenKind::Comma | TokenKind::Colon | TokenKind::LParen
            );
        let is_postfix = matches!(
            t.kind,
            TokenKind::Comma
                | TokenKind::Dot
                | TokenKind::RParen
                | TokenKind::RBracket
                | TokenKind::RBrace
                | TokenKind::Colon
        );
        if !out.is_empty() && !is_postfix && !prev_punct && !is_punct {
            out.push(' ');
        }
        out.push_str(&t.value);
        if t.kind == TokenKind::Newline {
            out.push('\n');
        }
        prev_punct = is_punct;
    }
    Ok(Value::Text(out))
}

pub fn len(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    expect_one("len", args)?;
    let toks = expect_tokens("len", &args[0])?;
    Ok(Value::Num(Num::small(toks.len() as i64)))
}

pub fn get(_vm: &mut crate::vm::Vm, args: &[Value]) -> R<Value> {
    if args.len() != 2 {
        return Err(err("std.tokens.get: 需要 2 个实参"));
    }
    let toks = expect_tokens("get", &args[0])?;
    let i = expect_index("get", &args[1])?;
    let idx = usize::try_from(i).map_err(|_| err("std.tokens.get: 越界"))?;
    toks.get(idx)
        .map(|t| Value::Token(t.clone()))
        .ok_or_else(|| err("std.tokens.get: 越界"))
}
