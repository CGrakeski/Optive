use crate::ast::{
    BinaryOp, Block, CallArg, CatchClause, CatchPattern, DelTarget, DestructElem, DestructPattern,
    DictDestructEntry, EnumMemberDecl, EnumMethodDecl, Expr, ExprKind, FStringPart, ForItem,
    FuncParam, LValue, LocatedStmt, MatchCase, ModuleRef, Pattern, PatternElem, Program,
    ProtocolMember, RET_WRAPPER_VAL, SelectCase, SourceLoc, Stmt, StructField, StructMethod,
    UnaryOp, UseItem, VariantCaseDecl, Visibility, fill_placeholders,
};
use crate::error::ParseError;
use crate::lexer::Lexer;
use crate::token::{Token, TokenKind};

mod declarations;
mod expressions;
mod patterns;
mod statements;

// Recursive-descent frames in debug builds are large; these limits keep both
// parsing and later recursive AST passes inside a 1 MiB main-thread stack.
const MAX_PARSE_DEPTH: usize = 10;
const MAX_PARSE_CHAIN: usize = 32;

fn stmt_accepts_visibility(stmt: &Stmt) -> bool {
    matches!(
        stmt,
        Stmt::VarDecl { .. }
            | Stmt::DestructDecl { .. }
            | Stmt::FuncDecl { .. }
            | Stmt::ProtocolDecl { .. }
            | Stmt::StructDecl { .. }
            | Stmt::MacroDecl { .. }
            | Stmt::FriendFuncDecl { .. }
            | Stmt::EnumDecl { .. }
            | Stmt::VariantDecl { .. }
    )
}

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    paren_depth: usize,
    bracket_depth: usize,
    brace_depth: usize,
    /// Recursive expression / block nesting budget; bounds parser stack use on
    /// untrusted source and therefore also bounds AST depth reached later.
    expr_depth: usize,
    stmt_depth: usize,
    /// 仅在管道右侧与返回包装器中为 true；其余位置的 `_` 在解析期报错。
    allow_placeholder: bool,
    next_pipe_id: usize,
    /// 解析任意表达式装饰器时禁止 `parse_pipeline` 递归探测装饰器前缀。
    parsing_decorator_expr: bool,
}

impl Parser {
    fn with_expr_depth<R>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Result<R, ParseError>,
    ) -> Result<R, ParseError> {
        if self.expr_depth >= MAX_PARSE_DEPTH {
            return Err(self.error("expression nesting is too deep"));
        }
        self.expr_depth += 1;
        let result = parse(self);
        self.expr_depth -= 1;
        result
    }

    fn check_parse_chain(&self, count: usize) -> Result<(), ParseError> {
        if count > MAX_PARSE_CHAIN {
            Err(self.error("expression chain is too deep"))
        } else {
            Ok(())
        }
    }

    pub fn parse(source: &str) -> Result<Program, ParseError> {
        let tokens = Self::lex(source)?;
        let mut p = Self {
            tokens,
            pos: 0,
            paren_depth: 0,
            bracket_depth: 0,
            brace_depth: 0,
            expr_depth: 0,
            stmt_depth: 0,
            allow_placeholder: false,
            next_pipe_id: 0,
            parsing_decorator_expr: false,
        };
        let mut stmts = Vec::new();
        p.skip_newlines_only();
        while !p.is_at_end() {
            stmts.push(p.parse_stmt()?);
            if !p.at_top_level_stmt_boundary() {
                return Err(p.error("unexpected token; statements must be separated by a newline"));
            }
            p.skip_newlines_only();
        }
        Ok(Program { stmts })
    }

    /// 既有 token 串 → Program（`std.tokens.parse` 与 bind 的 token 路径）。
    pub fn parse_tokens(mut tokens: Vec<Token>) -> Result<Program, ParseError> {
        if tokens.last().map(|t| t.kind) != Some(TokenKind::End) {
            let (line, column) = tokens.last().map(|t| (t.line, t.column)).unwrap_or((1, 1));
            tokens.push(Token::new(TokenKind::End, String::new(), line, column));
        }
        let mut p = Self {
            tokens,
            pos: 0,
            paren_depth: 0,
            bracket_depth: 0,
            brace_depth: 0,
            expr_depth: 0,
            stmt_depth: 0,
            allow_placeholder: false,
            next_pipe_id: 0,
            parsing_decorator_expr: false,
        };
        let mut stmts = Vec::new();
        p.skip_newlines_only();
        while !p.is_at_end() {
            stmts.push(p.parse_stmt()?);
            if !p.at_top_level_stmt_boundary() {
                return Err(p.error("unexpected token; statements must be separated by a newline"));
            }
            p.skip_newlines_only();
        }
        Ok(Program { stmts })
    }

    /// 解析单个表达式，行列从 `1:1` 起算（独立源码片段的兼容入口）。
    /// f-string 插值必须使用 [`Self::parse_expr_at_source`] 传入绝对起点。
    pub fn parse_expr_from_source(source: &str) -> Result<Expr, ParseError> {
        Self::parse_expr_at_source(source, SourceLoc::new(1, 1))
    }

    /// 从指定的绝对源码位置解析单个表达式。词法器 token 与 AST 节点 `loc`
    /// 从源头即绝对坐标，ParseError 亦无需事后重映射。
    pub fn parse_expr_at_source(source: &str, start: SourceLoc) -> Result<Expr, ParseError> {
        let tokens = Self::lex_at(source, start)?;
        let mut p = Self {
            tokens,
            pos: 0,
            paren_depth: 0,
            bracket_depth: 0,
            brace_depth: 0,
            expr_depth: 0,
            stmt_depth: 0,
            allow_placeholder: false,
            next_pipe_id: 0,
            parsing_decorator_expr: false,
        };
        let expr = p.parse_expr()?;
        if !p.is_at_end() {
            return Err(ParseError::here(
                p.current().line,
                p.current().column,
                "unexpected tokens after expression",
            ));
        }
        Ok(expr)
    }

    pub fn lex(source: &str) -> Result<Vec<Token>, ParseError> {
        Self::lex_at(source, SourceLoc::new(1, 1))
    }

    pub fn lex_at(source: &str, start: SourceLoc) -> Result<Vec<Token>, ParseError> {
        Lexer::new_at(source, start.line, start.column)
            .tokenize()
            .map_err(|e| match e {
                crate::error::LexError::Message {
                    line,
                    column,
                    message,
                } => ParseError::Message {
                    line,
                    column,
                    message: format!("lex error: {message}"),
                },
            })
    }

    fn current(&self) -> &Token {
        &self.tokens[self.pos]
    }

    fn is_at_end(&self) -> bool {
        self.current().kind == TokenKind::End
    }

    fn advance(&mut self) -> Token {
        let t = self.tokens[self.pos].clone();
        if t.kind != TokenKind::End {
            self.pos += 1;
        }
        t
    }

    fn check(&self, kind: TokenKind) -> bool {
        self.current().kind == kind
    }

    fn match_kind(&mut self, kind: TokenKind) -> bool {
        // 表达式中的行/块注释在匹配前丢弃；语句级注释由 parse_stmt 单独收取。
        if !matches!(kind, TokenKind::LineComment | TokenKind::BlockComment) {
            while matches!(
                self.current().kind,
                TokenKind::LineComment | TokenKind::BlockComment
            ) {
                self.advance();
            }
        }
        if self.check(kind) {
            self.advance();
            true
        } else {
            false
        }
    }

    /// 语法上此处需要一个块：`{ ... }` 或空块糖 `...`。
    fn check_block_start(&self) -> bool {
        matches!(self.current().kind, TokenKind::LBrace | TokenKind::Ellipsis)
    }

    fn expect(&mut self, kind: TokenKind, msg: &str) -> Result<Token, ParseError> {
        while matches!(
            self.current().kind,
            TokenKind::LineComment | TokenKind::BlockComment
        ) {
            self.advance();
        }
        if self.check(kind) {
            Ok(self.advance())
        } else {
            Err(self.error(msg))
        }
    }

    fn error(&self, msg: &str) -> ParseError {
        ParseError::here(self.current().line, self.current().column, msg)
    }

    fn loc_here(&self) -> SourceLoc {
        SourceLoc::new(self.current().line, self.current().column)
    }

    fn skip_newlines(&mut self) {
        // 表达式等上下文：换行与注释均可跳过（注释不进中间 AST）。
        while matches!(
            self.current().kind,
            TokenKind::Newline | TokenKind::LineComment | TokenKind::BlockComment
        ) {
            self.advance();
        }
    }

    /// 仅跳过换行，保留注释 token（语句边界用，以便收成 `Stmt::Comment`）。
    fn skip_newlines_only(&mut self) {
        while self.match_kind_raw(TokenKind::Newline) {}
    }

    /// 顶层禁止同一行并排语句（`1 2 3`）。换行可能已被表达式里的
    /// `skip_newlines` 吃掉（为了 `1\n+\n2`），故用上一 token 的行号判断。
    fn at_top_level_stmt_boundary(&self) -> bool {
        let kind = self.current().kind;
        if matches!(
            kind,
            TokenKind::End | TokenKind::Newline | TokenKind::LineComment | TokenKind::BlockComment
        ) {
            return true;
        }
        let Some(prev) = self.pos.checked_sub(1).and_then(|i| self.tokens.get(i)) else {
            return true;
        };
        if matches!(
            prev.kind,
            TokenKind::Newline | TokenKind::LineComment | TokenKind::BlockComment
        ) {
            return true;
        }
        self.current().line > prev.line
    }

    fn match_kind_raw(&mut self, kind: TokenKind) -> bool {
        if self.current().kind == kind {
            self.advance();
            true
        } else {
            false
        }
    }

    /// 语句位置的 `{...}`：字典/集合字面量 vs 语句块。
    ///
    /// - `{}` / `{k: v}` / `{a, b}` → 字面量
    /// - `{ let x = 1 }` 等以语句关键字开头 → 块
    /// - `{ expr }` 单表达式（含 `{{}}`）→ 字面量，与表达式位置一致
    /// - `{ expr1 \n expr2 }` 深度 1 上多条语句 → 块
    fn brace_starts_dict(&self) -> bool {
        let mut i = self.pos;
        if self.tokens.get(i).map(|t| t.kind) != Some(TokenKind::LBrace) {
            return false;
        }
        i += 1;
        while i < self.tokens.len()
            && matches!(
                self.tokens[i].kind,
                TokenKind::Newline | TokenKind::LineComment | TokenKind::BlockComment
            )
        {
            i += 1;
        }
        if i >= self.tokens.len() {
            return false;
        }
        if self.tokens[i].kind == TokenKind::RBrace {
            return true;
        }
        match self.tokens[i].kind {
            TokenKind::KwLet
            | TokenKind::KwVar
            | TokenKind::KwFunc
            | TokenKind::KwIf
            | TokenKind::KwWhile
            | TokenKind::KwFor
            | TokenKind::KwLoop
            | TokenKind::KwReturn
            | TokenKind::KwBreak
            | TokenKind::KwContinue
            | TokenKind::KwDefer
            | TokenKind::KwThrow
            | TokenKind::KwTry
            | TokenKind::KwStruct
            | TokenKind::KwProtocol
            | TokenKind::KwTyped
            | TokenKind::KwMacro
            | TokenKind::KwEnum
            | TokenKind::KwVariant
            | TokenKind::KwMatch
            | TokenKind::KwWith
            | TokenKind::KwImport
            | TokenKind::KwDel => return false,
            _ => {}
        }
        let mut brace_depth: usize = 1;
        let mut paren_depth: usize = 0;
        let mut bracket_depth: usize = 0;
        let mut j = i;
        let mut saw_collection_marker = false;
        let mut saw_stmt_break = false;
        while j < self.tokens.len() && brace_depth > 0 {
            match self.tokens[j].kind {
                TokenKind::LBrace => brace_depth += 1,
                TokenKind::RBrace => brace_depth -= 1,
                TokenKind::LParen => paren_depth += 1,
                TokenKind::RParen => paren_depth = paren_depth.saturating_sub(1),
                TokenKind::LBracket => bracket_depth += 1,
                TokenKind::RBracket => bracket_depth = bracket_depth.saturating_sub(1),
                // 只把花括号顶层、且不在 ()/[] 内的 `,`/`:` 当作集合/字典标记。
                TokenKind::Colon | TokenKind::Comma
                    if brace_depth == 1 && paren_depth == 0 && bracket_depth == 0 =>
                {
                    saw_collection_marker = true;
                }
                // 顶层赋值（`flag = ...` / `obj.x = ...` / `xs[i] = ...`）是语句
                // 而不是字典条目；不得把它归类成字面量块。
                TokenKind::Assign if brace_depth == 1 && paren_depth == 0 && bracket_depth == 0 => {
                    return false;
                }
                TokenKind::Newline
                    if brace_depth == 1 && paren_depth == 0 && bracket_depth == 0 =>
                {
                    let mut k = j + 1;
                    while k < self.tokens.len() && self.tokens[k].kind == TokenKind::Newline {
                        k += 1;
                    }
                    if k < self.tokens.len() && self.tokens[k].kind != TokenKind::RBrace {
                        // 深度 1 上换行后又有内容：多语句块（`{ a \n b }`），
                        // 除非已见 `,`/`:`（多行集合/字典字面量）。
                        // 在 () / [] 内的换行（如 `{ foo(\n  x\n) }`）不算语句分隔。
                        if !saw_collection_marker {
                            saw_stmt_break = true;
                        }
                    }
                }
                _ => {}
            }
            j += 1;
        }
        if saw_collection_marker {
            return true;
        }
        // 单表达式花括号：与 `a = {expr}` 一致，按集合/字典字面量解析。
        !saw_stmt_break
    }

    fn parse_stmt(&mut self) -> Result<LocatedStmt, ParseError> {
        if self.stmt_depth >= MAX_PARSE_DEPTH {
            return Err(self.error("statement nesting is too deep"));
        }
        self.stmt_depth += 1;
        let result = self.parse_stmt_inner();
        self.stmt_depth -= 1;
        result
    }

    fn parse_stmt_inner(&mut self) -> Result<LocatedStmt, ParseError> {
        self.skip_newlines_only();
        let line = self.current().line;
        let column = self.current().column;
        if matches!(
            self.current().kind,
            TokenKind::LineComment | TokenKind::BlockComment
        ) {
            let tok = self.advance();
            return Ok(LocatedStmt {
                line,
                column,
                stmt: Stmt::Comment {
                    is_block: tok.kind == TokenKind::BlockComment,
                    text: tok.value,
                },
            });
        }
        Ok(LocatedStmt {
            line,
            column,
            stmt: self.parse_stmt_body()?,
        })
    }

    fn parse_stmt_body(&mut self) -> Result<Stmt, ParseError> {
        self.skip_newlines();
        let modifier_line = self.current().line;
        let modifier_column = self.current().column;
        let vis = self.parse_visibility();
        let is_const = self.match_kind(TokenKind::KwConst);
        if vis == Visibility::Exported {
            let stmt = self.parse_stmt_after_modifiers(vis, is_const)?;
            if !stmt_accepts_visibility(&stmt) {
                return Err(ParseError::here(
                    modifier_line,
                    modifier_column,
                    "`export` can only modify a declaration (func, let, var, const, struct, enum, variant, protocol, friend func, or macro)",
                ));
            }
            return Ok(stmt);
        }
        self.parse_stmt_after_modifiers(vis, is_const)
    }
}

pub(super) fn expr_to_pattern(expr: Expr) -> Result<Pattern, ParseError> {
    let loc = expr.loc;
    match expr.kind {
        ExprKind::Call { callee, args } => {
            let type_name = callee_to_pattern_name(*callee)?;
            let mut pat_args = Vec::new();
            for arg in args {
                pat_args.push(call_arg_to_pattern(arg.value)?);
            }
            Ok(Pattern::Call {
                type_name,
                args: pat_args,
            })
        }
        // `(x)` / 值位置上的裸名字：与变量当前值比较。
        kind => Ok(Pattern::Value(Box::new(Expr::new(loc, kind)))),
    }
}

/// 构造器实参如 `Point(a, b)`：裸标识符视为字段绑定。
fn call_arg_to_pattern(expr: Expr) -> Result<Pattern, ParseError> {
    let loc = expr.loc;
    match expr.kind {
        ExprKind::Var(name) => Ok(Pattern::Bind(name)),
        other => expr_to_pattern(Expr::new(loc, other)),
    }
}

fn callee_to_pattern_name(callee: Expr) -> Result<String, ParseError> {
    match callee.kind {
        ExprKind::Var(name) => Ok(name),
        ExprKind::Member { object, field } => {
            let base = callee_to_pattern_name(*object)?;
            Ok(format!("{base}.{field}"))
        }
        _ => Err(ParseError::Message {
            line: 0,
            column: 0,
            message: "expected constructor name in match pattern".into(),
        }),
    }
}

pub(super) fn expr_to_lvalue(expr: Expr) -> Result<LValue, ParseError> {
    match expr.kind {
        ExprKind::Var(name) => Ok(LValue::Name(name)),
        ExprKind::Member { object, field } => Ok(LValue::Member { object, field }),
        ExprKind::Index { object, index } => Ok(LValue::Index { object, index }),
        ExprKind::Slice {
            object,
            start,
            end,
            step,
        } => Ok(LValue::Slice {
            object,
            start,
            end,
            step,
        }),
        _ => Err(ParseError::Message {
            line: 0,
            column: 0,
            message: "invalid assignment target".into(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_addition() {
        let p = Parser::parse("1 + 2").unwrap();
        assert_eq!(p.stmts.len(), 1);
    }

    #[test]
    fn parse_func() {
        let p = Parser::parse("func f(x) { return x + 1 }").unwrap();
        assert_eq!(p.stmts.len(), 1);
    }
}
