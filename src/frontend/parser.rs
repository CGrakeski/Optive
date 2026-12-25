use crate::ast::{
    fill_placeholders, BinaryOp, Block, CallArg, CatchClause, CatchPattern, DelTarget,
    DestructElem, DestructPattern, DictDestructEntry, EnumMemberDecl, EnumMethodDecl, Expr,
    ExprKind, FStringPart, ForItem, FuncParam, LValue, LocatedStmt, MatchCase, ModuleRef, Pattern,
    PatternElem, Program, ProtocolMember, SelectCase, SourceLoc, Stmt, StructField, StructMethod,
    UnaryOp, UseItem, VariantCaseDecl, Visibility, RET_WRAPPER_VAL,
};
use crate::error::ParseError;
use crate::lexer::Lexer;
use crate::token::{Token, TokenKind};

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
    /// 仅在管道右侧与返回包装器中为 true；其余位置的 `_` 在解析期报错。
    allow_placeholder: bool,
    next_pipe_id: usize,
    /// 解析任意表达式装饰器时禁止 `parse_pipeline` 递归探测装饰器前缀。
    parsing_decorator_expr: bool,
}

impl Parser {
    pub fn parse(source: &str) -> Result<Program, ParseError> {
        let tokens = Self::lex(source)?;
        let mut p = Self {
            tokens,
            pos: 0,
            paren_depth: 0,
            bracket_depth: 0,
            brace_depth: 0,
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
            | TokenKind::KwUse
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
                    "`export` can only modify a declaration (func, gen, let, var, const, struct, enum, variant, protocol, friend func, or macro)",
                ));
            }
            return Ok(stmt);
        }
        self.parse_stmt_after_modifiers(vis, is_const)
    }

    fn parse_stmt_after_modifiers(
        &mut self,
        vis: Visibility,
        is_const: bool,
    ) -> Result<Stmt, ParseError> {
        // 语句位置也可以写块；`...` 在此同样是空块（故 `{...}` 自然是 `{{}}`）。
        if vis == Visibility::Default && !is_const && self.match_kind(TokenKind::Ellipsis) {
            return Ok(Stmt::Block(Block::new()));
        }

        if self.match_kind(TokenKind::KwWith) && self.check(TokenKind::LParen) {
            return self.parse_with_stmt();
        }

        let mut decorators = self.parse_decorator_prefix()?;
        if self.match_kind(TokenKind::KwWith) {
            decorators.extend(self.parse_decorator_prefix()?);
            self.expect(TokenKind::KwMake, "expected 'make' after with")?;
            if self.match_kind(TokenKind::KwFunc) {
                return self.parse_func_decl(vis, decorators, false, false);
            }
            if self.match_kind(TokenKind::KwGen) {
                return self.parse_func_decl(vis, decorators, true, false);
            }
            if self.check(TokenKind::KwDo) {
                let loc = self.loc_here();
                self.advance();
                let do_expr = self.parse_do_func_expr(loc)?;
                return Ok(Stmt::Expr(Self::apply_decorators_to_expr(
                    decorators, do_expr,
                )));
            }
            return Err(self.error("expected 'func', 'gen', or 'do' after with make"));
        }
        if !is_const && self.match_kind(TokenKind::KwFunc) {
            return self.parse_func_decl(vis, decorators, false, false);
        }
        if !is_const && self.match_kind(TokenKind::KwGen) {
            return self.parse_func_decl(vis, decorators, true, false);
        }

        if is_const {
            if self.match_kind(TokenKind::KwMacro) {
                return self.parse_macro_decl(vis, true);
            }
            if self.match_kind(TokenKind::KwFunc) {
                return self.parse_func_decl(vis, decorators, false, true);
            }
            // 常量声明是 `const NAME = expr`，不再接受冗余的 `const let/var`。
            return self.parse_var_decl(vis, true, false);
        }
        if self.match_kind(TokenKind::KwLet) {
            return self.parse_var_or_destruct_decl(vis, false, false);
        }
        if self.match_kind(TokenKind::KwVar) {
            return self.parse_var_or_destruct_decl(vis, false, true);
        }
        if !decorators.is_empty() {
            if self.check(TokenKind::KwDo) {
                let loc = self.loc_here();
                self.advance();
                let do_expr = self.parse_do_func_expr(loc)?;
                return Ok(Stmt::Expr(Self::apply_decorators_to_expr(
                    decorators, do_expr,
                )));
            }
            return Err(self.error("decorators must precede func or do"));
        }
        if self.match_kind(TokenKind::KwMacro) {
            return self.parse_macro_decl(vis, false);
        }
        if self.match_kind(TokenKind::KwFriend) {
            return self.parse_friend_func_decl(vis);
        }
        if self.match_kind(TokenKind::KwReturn) {
            let expr = if self.is_expr_start() {
                Some(self.parse_expr()?)
            } else {
                None
            };
            return Ok(Stmt::Return(expr));
        }
        if self.match_kind(TokenKind::KwYield) {
            // `yield from expr`
            if self.check(TokenKind::Identifier) && self.current().value == "from" {
                self.advance();
                let expr = self.parse_expr()?;
                return Ok(Stmt::YieldFrom(expr));
            }
            let expr = if self.is_expr_start() {
                Some(self.parse_expr()?)
            } else {
                None
            };
            return Ok(Stmt::Yield(expr));
        }
        if self.check(TokenKind::KwIf) {
            if self.tokens.get(self.pos + 1).map(|t| t.kind) == Some(TokenKind::LParen) {
                return self.parse_if();
            }
            let saved = self.pos;
            self.advance();
            let cond = self.parse_is_ex(false)?;
            if self.check_block_start() {
                let then_block = self.parse_body_block()?;
                let mut elifs = Vec::new();
                loop {
                    if self.match_kind(TokenKind::KwElif) {
                        self.expect(TokenKind::LParen, "expected '(' after elif")?;
                        let c = self.parse_is_ex(false)?;
                        self.expect(TokenKind::RParen, "expected ')'")?;
                        elifs.push((c, self.parse_body_block()?));
                        continue;
                    }
                    if self.match_kind(TokenKind::KwElse) {
                        if self.match_kind(TokenKind::KwIf) {
                            let c = self.parse_is_ex(false)?;
                            if !self.check_block_start() {
                                return Err(self.error("expected '{' after else-if condition"));
                            }
                            elifs.push((c, self.parse_body_block()?));
                            continue;
                        }
                        return Ok(Stmt::If {
                            cond,
                            then_block,
                            elifs,
                            else_block: Some(self.parse_body_block()?),
                        });
                    }
                    break;
                }
                return Ok(Stmt::If {
                    cond,
                    then_block,
                    elifs,
                    else_block: None,
                });
            }
            self.pos = saved;
            return Ok(Stmt::Expr(self.parse_expr()?));
        }
        let loop_label = if self.check(TokenKind::Identifier)
            && matches!(
                self.tokens.get(self.pos + 1).map(|t| t.kind),
                Some(TokenKind::KwWhile | TokenKind::KwLoop | TokenKind::KwFor)
            )
            && self.tokens[self.pos + 1].line == self.current().line
        {
            let label = self.current().value.clone();
            self.advance();
            Some(label)
        } else {
            None
        };
        if self.match_kind(TokenKind::KwWhile) {
            self.expect(TokenKind::LParen, "expected '(' after while")?;
            let cond = self.parse_expr()?;
            self.expect(TokenKind::RParen, "expected ')'")?;
            let body = self.parse_body_block()?;
            return Ok(Stmt::While {
                label: loop_label,
                cond,
                body,
            });
        }
        if self.match_kind(TokenKind::KwLoop) {
            let count = if self.check(TokenKind::LParen) {
                self.advance();
                let e = self.parse_expr()?;
                self.expect(TokenKind::RParen, "expected ')'")?;
                Some(e)
            } else {
                None
            };
            let body = self.parse_block()?;
            return Ok(Stmt::Loop {
                label: loop_label,
                count,
                body,
            });
        }
        if self.match_kind(TokenKind::KwFor) {
            return self.parse_for(loop_label);
        }
        if self.match_kind(TokenKind::KwBreak) {
            let keyword_line = self.tokens[self.pos - 1].line;
            let label = if self.check(TokenKind::Identifier) && self.current().line == keyword_line
            {
                let value = self.current().value.clone();
                self.advance();
                Some(value)
            } else {
                None
            };
            return Ok(Stmt::Break(label));
        }
        if self.match_kind(TokenKind::KwContinue) {
            let keyword_line = self.tokens[self.pos - 1].line;
            let label = if self.check(TokenKind::Identifier) && self.current().line == keyword_line
            {
                let value = self.current().value.clone();
                self.advance();
                Some(value)
            } else {
                None
            };
            return Ok(Stmt::Continue(label));
        }
        if self.match_kind(TokenKind::KwDefer) {
            return Ok(Stmt::Defer(self.parse_block()?));
        }
        if self.match_kind(TokenKind::KwThrow) {
            return Ok(Stmt::Throw(self.parse_expr()?));
        }
        if self.match_kind(TokenKind::KwTry) {
            return self.parse_try();
        }
        if self.match_kind(TokenKind::KwMatch) {
            return self.parse_match();
        }
        if self.match_kind(TokenKind::KwDel) {
            return Ok(Stmt::Del(self.parse_del_target()?));
        }
        if self.match_kind(TokenKind::KwImport) {
            return self.parse_import();
        }
        if self.match_kind(TokenKind::KwUse) {
            return self.parse_use();
        }
        if self.match_kind(TokenKind::KwTyped) {
            self.expect(TokenKind::KwStruct, "expected struct after typed")?;
            return self.parse_struct(vis, true);
        }
        if self.match_kind(TokenKind::KwStruct) {
            return self.parse_struct(vis, false);
        }
        if self.match_kind(TokenKind::KwEnum) {
            return self.parse_enum(vis);
        }
        if self.match_kind(TokenKind::KwVariant) {
            return self.parse_variant(vis);
        }
        if self.match_kind(TokenKind::KwProtocol) {
            return self.parse_protocol_decl(vis);
        }
        // A leading `{` is otherwise ambiguous with a dictionary literal or
        // statement block. Give an explicit object pattern followed by `=`
        // priority, then roll back and use the normal brace classifier.
        if self.check(TokenKind::LBrace) {
            let saved = self.pos;
            if let Ok(pattern) = self.parse_destruct_pattern() {
                if self.match_kind(TokenKind::Assign) {
                    let value = self.parse_expr()?;
                    return Ok(Stmt::DestructAssign { pattern, value });
                }
            }
            self.pos = saved;
        }
        if self.check(TokenKind::LBrace) && self.brace_starts_dict() {
            let expr = self.parse_expr()?;
            return Ok(Stmt::Expr(expr));
        }
        // `parse_block_inner` 自己消费 `{`，此处不可先 match。
        if self.check(TokenKind::LBrace) {
            let body = self.parse_block_inner()?;
            return Ok(Stmt::Block(body));
        }

        // 解构赋值：`(x, y) = ...` / `[a, *rest] = ...`
        if self.check(TokenKind::LParen) || self.check(TokenKind::LBracket) {
            let saved = self.pos;
            if let Ok(pattern) = self.parse_destruct_pattern() {
                if self.match_kind(TokenKind::Assign) {
                    let value = self.parse_expr()?;
                    return Ok(Stmt::DestructAssign { pattern, value });
                }
            }
            self.pos = saved;
        }

        // 赋值或表达式语句
        let expr = self.parse_expr()?;
        if self.match_kind(TokenKind::Assign) {
            let value = self.parse_expr()?;
            let target = expr_to_lvalue(expr)?;
            return Ok(Stmt::Assign { target, value });
        }
        Ok(Stmt::Expr(expr))
    }

    fn parse_del_target(&mut self) -> Result<DelTarget, ParseError> {
        let expr = self.parse_postfix()?;
        match &expr.kind {
            ExprKind::Var(name) => Ok(DelTarget::Name(name.clone())),
            ExprKind::Member { object, field } => Ok(DelTarget::Member {
                object: object.clone(),
                field: field.clone(),
            }),
            ExprKind::Index { object, index } => Ok(DelTarget::Index {
                object: object.clone(),
                index: index.clone(),
            }),
            _ => Err(self.error("invalid del target")),
        }
    }

    fn parse_visibility(&mut self) -> Visibility {
        if self.match_kind(TokenKind::KwExport) {
            Visibility::Exported
        } else {
            Visibility::Default
        }
    }

    fn parse_var_or_destruct_decl(
        &mut self,
        visibility: Visibility,
        is_const: bool,
        is_var_kw: bool,
    ) -> Result<Stmt, ParseError> {
        if self.check(TokenKind::LParen)
            || self.check(TokenKind::LBracket)
            || self.check(TokenKind::LBrace)
            || self.check(TokenKind::Placeholder)
        {
            let pattern = self.parse_destruct_pattern()?;
            self.expect(
                TokenKind::Assign,
                "expected '=' in destructuring declaration",
            )?;
            let init = self.parse_expr()?;
            return Ok(Stmt::DestructDecl {
                visibility,
                is_const,
                is_var: is_var_kw,
                pattern,
                init,
            });
        }
        self.parse_var_decl(visibility, is_const, is_var_kw)
    }

    fn parse_var_decl(
        &mut self,
        visibility: Visibility,
        is_const: bool,
        is_var_kw: bool,
    ) -> Result<Stmt, ParseError> {
        let name = self
            .expect(TokenKind::Identifier, "expected variable name")?
            .value;
        let (type_expr, type_strong) = self.parse_optional_type()?;
        self.expect(TokenKind::Assign, "expected '=' in variable declaration")?;
        let init = self.parse_expr()?;
        Ok(Stmt::VarDecl {
            visibility,
            is_const,
            is_var: is_var_kw,
            name,
            type_expr,
            type_strong,
            init: Some(init),
        })
    }

    /// `(a, [b, *rest], _)` / `[x, y]` / `name` / `_`
    fn parse_destruct_pattern(&mut self) -> Result<DestructPattern, ParseError> {
        if self.match_kind(TokenKind::Placeholder) {
            return Ok(DestructPattern::Discard);
        }
        if self.match_kind(TokenKind::LParen) {
            let elems = self.parse_destruct_elem_list(TokenKind::RParen, "')'")?;
            return Ok(DestructPattern::Tuple(elems));
        }
        if self.match_kind(TokenKind::LBracket) {
            let elems = self.parse_destruct_elem_list(TokenKind::RBracket, "']'")?;
            return Ok(DestructPattern::List(elems));
        }
        if self.match_kind(TokenKind::LBrace) {
            return self.parse_dict_destruct_pattern();
        }
        if self.check(TokenKind::Identifier) {
            return Ok(DestructPattern::Name(self.advance().value));
        }
        Err(self.error("expected destructuring pattern"))
    }

    fn parse_dict_destruct_pattern(&mut self) -> Result<DestructPattern, ParseError> {
        let mut entries = Vec::new();
        let mut rest = None;
        let mut keys = std::collections::HashSet::new();
        let mut bindings = std::collections::HashSet::new();
        self.skip_newlines();
        while !self.check(TokenKind::RBrace) {
            if self.match_kind(TokenKind::StarStar) {
                if rest.is_some() {
                    return Err(self.error("multiple **rest bindings in object destructuring"));
                }
                let name = self
                    .expect(
                        TokenKind::Identifier,
                        "expected name after '**' in object destructuring",
                    )?
                    .value;
                if !bindings.insert(name.clone()) {
                    return Err(self.error("duplicate binding in object destructuring"));
                }
                rest = Some(name);
            } else {
                let key = self
                    .expect(
                        TokenKind::Identifier,
                        "expected key name in object destructuring",
                    )?
                    .value;
                if !keys.insert(key.clone()) {
                    return Err(self.error("duplicate key in object destructuring"));
                }
                self.expect(
                    TokenKind::Assign,
                    "expected '=' after object destructuring key",
                )?;

                // A lone identifier is an explicit destination binding:
                // `x = left`. Any other expression is a default for the same
                // name: `retries = 3`. Bare `{ name }` is deliberately invalid.
                let (binding, default) = if self.check(TokenKind::Identifier)
                    && matches!(
                        self.tokens.get(self.pos + 1).map(|token| token.kind),
                        Some(TokenKind::Comma | TokenKind::RBrace | TokenKind::Newline)
                    ) {
                    (self.advance().value, None)
                } else {
                    (key.clone(), Some(self.parse_expr()?))
                };
                if !bindings.insert(binding.clone()) {
                    return Err(self.error("duplicate binding in object destructuring"));
                }
                entries.push(DictDestructEntry {
                    key,
                    binding,
                    default,
                });
            }
            self.skip_newlines();
            if self.match_kind(TokenKind::Comma) {
                self.skip_newlines();
                continue;
            }
            break;
        }
        self.expect(
            TokenKind::RBrace,
            "expected '}' in object destructuring pattern",
        )?;
        Ok(DestructPattern::Dict { entries, rest })
    }

    fn parse_destruct_elem_list(
        &mut self,
        end: TokenKind,
        end_label: &str,
    ) -> Result<Vec<DestructElem>, ParseError> {
        let mut elems = Vec::new();
        let mut saw_rest = false;
        self.skip_newlines();
        if self.check(end) {
            self.advance();
            return Ok(elems);
        }
        loop {
            self.skip_newlines();
            elems.push(self.parse_destruct_elem(&mut saw_rest)?);
            self.skip_newlines();
            if self.match_kind(TokenKind::Comma) {
                self.skip_newlines();
                if self.check(end) {
                    break;
                }
                continue;
            }
            break;
        }
        self.skip_newlines();
        self.expect(
            end,
            &format!("expected {end_label} in destructuring pattern"),
        )?;
        Ok(elems)
    }

    fn parse_destruct_elem(&mut self, saw_rest: &mut bool) -> Result<DestructElem, ParseError> {
        if self.match_kind(TokenKind::Star) {
            if *saw_rest {
                return Err(self.error("multiple *rest in destructuring pattern"));
            }
            *saw_rest = true;
            if self.match_kind(TokenKind::Placeholder) {
                return Ok(DestructElem::RestDiscard);
            }
            let name = self
                .expect(
                    TokenKind::Identifier,
                    "expected name after '*' in destructuring",
                )?
                .value;
            return Ok(DestructElem::Rest(name));
        }
        Ok(DestructElem::Pat(self.parse_destruct_pattern()?))
    }

    /// `: T` / `:: T` — 注解是普通表达式（`num`、`list[num]`、`type(do(){})`、`C.types.int`…）。
    fn parse_optional_type(&mut self) -> Result<(Option<Expr>, bool), ParseError> {
        let strong = if self.match_kind(TokenKind::ColonColon) {
            true
        } else if self.match_kind(TokenKind::Colon) {
            false
        } else {
            return Ok((None, false));
        };
        Ok((Some(self.parse_type_annotation_expr()?), strong))
    }

    /// 类型注解位置的表达式：与 postfix 同级，覆盖 Call / Index / Member。
    fn parse_type_annotation_expr(&mut self) -> Result<Expr, ParseError> {
        self.parse_postfix_no_macro()
    }

    fn parse_decorator_prefix(&mut self) -> Result<Vec<Expr>, ParseError> {
        if self.parsing_decorator_expr {
            return Ok(Vec::new());
        }
        let start = self.pos;
        let mut decos = Vec::new();
        loop {
            if !decos.is_empty() && self.decorator_target_here() {
                return Ok(decos);
            }

            let expr_start = self.pos;
            self.parsing_decorator_expr = true;
            let parsed = self.parse_expr();
            self.parsing_decorator_expr = false;
            let Ok(deco) = parsed else {
                self.pos = start;
                return Ok(Vec::new());
            };
            if self.pos == expr_start {
                self.pos = start;
                return Ok(Vec::new());
            }

            let previous_line = self.tokens[self.pos - 1].line;
            if self.current().line != previous_line {
                self.pos = start;
                return Ok(Vec::new());
            }
            decos.push(deco);

            if self.decorator_target_here() {
                return Ok(decos);
            }
            if !self.is_expr_start() {
                self.pos = start;
                return Ok(Vec::new());
            }
        }
    }

    fn decorator_target_here(&self) -> bool {
        matches!(
            self.current().kind,
            TokenKind::KwFunc | TokenKind::KwGen | TokenKind::KwDo
        ) || (self.current().kind == TokenKind::KwWith
            && self.tokens.get(self.pos + 1).map(|t| t.kind) == Some(TokenKind::KwMake))
    }

    fn apply_decorators_to_expr(decorators: Vec<Expr>, inner: Expr) -> Expr {
        let mut expr = inner;
        for deco in decorators.into_iter().rev() {
            {
                let __loc = expr.loc;
                expr = Expr::new(
                    __loc,
                    ExprKind::Call {
                        callee: Box::new(deco),
                        args: vec![CallArg {
                            name: None,
                            is_splat: false,
                            is_kwsplat: false,
                            value: expr,
                        }],
                    },
                );
            }
        }
        expr
    }

    fn parse_do_func_expr(&mut self, loc: SourceLoc) -> Result<Expr, ParseError> {
        // `do { ... }` ≈ `do() { ... } ()` — 无参 IIFE 糖。`do ...` 即空体。
        if self.check_block_start() {
            let body = self.parse_block()?;
            let do_func = Expr::new(
                loc,
                ExprKind::DoFunc {
                    params: Vec::new(),
                    return_type: None,
                    return_strong: false,
                    return_wrapper: None,
                    body,
                },
            );
            return Ok(Expr::new(
                loc,
                ExprKind::Call {
                    callee: Box::new(do_func),
                    args: Vec::new(),
                },
            ));
        }
        self.expect(TokenKind::LParen, "expected '(' or '{' after do")?;
        let params = self.parse_param_list()?;
        self.skip_newlines();
        self.expect(TokenKind::RParen, "expected ')'")?;
        let (return_type, return_strong, return_wrapper) = self.parse_optional_return()?;
        let body = self.parse_block()?;
        Ok(Expr::new(
            loc,
            ExprKind::DoFunc {
                params,
                return_type: return_type.map(Box::new),
                return_strong,
                return_wrapper: return_wrapper.map(Box::new),
                body,
            },
        ))
    }

    fn parse_with_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.expect(TokenKind::LParen, "expected '(' after with")?;
        self.skip_newlines();
        let context = self.parse_expr()?;
        let mut alias = None;
        if self.match_kind(TokenKind::KwAs) {
            alias = Some(self.parse_destruct_pattern()?);
        }
        self.skip_newlines();
        self.expect(TokenKind::RParen, "expected ')'")?;
        let body = self.parse_block()?;
        Ok(Stmt::With {
            context,
            alias,
            body,
        })
    }

    fn parse_type_param_list(&mut self) -> Result<Vec<(String, Option<Expr>)>, ParseError> {
        let mut params = Vec::new();
        loop {
            let pname = self
                .expect(TokenKind::Identifier, "expected type param name")?
                .value;
            let bound = if self.match_kind(TokenKind::Colon) {
                Some(self.parse_type_annotation_expr()?)
            } else {
                None
            };
            params.push((pname, bound));
            if !self.match_kind(TokenKind::Comma) {
                break;
            }
        }
        Ok(params)
    }

    fn parse_func_decl(
        &mut self,
        visibility: Visibility,
        decorators: Vec<Expr>,
        is_generator: bool,
        is_const: bool,
    ) -> Result<Stmt, ParseError> {
        let name = self
            .expect(TokenKind::Identifier, "expected function name")?
            .value;
        let type_params = if self.match_kind(TokenKind::LBracket) {
            let params = self.parse_type_param_list()?;
            self.expect(TokenKind::RBracket, "expected ']' after type params")?;
            params
        } else {
            Vec::new()
        };
        self.expect(TokenKind::LParen, "expected '('")?;
        let params = self.parse_param_list()?;
        self.skip_newlines();
        self.expect(TokenKind::RParen, "expected ')'")?;
        let descriptors = self.parse_function_descriptors()?;
        if is_const && !descriptors.is_empty() {
            return Err(self.error("const func does not support runtime function descriptors"));
        }
        let (return_type, return_strong, return_wrapper) = self.parse_optional_return()?;
        let body = self.parse_block()?;
        Ok(Stmt::FuncDecl {
            visibility,
            is_const,
            decorators,
            name,
            type_params,
            params,
            descriptors,
            return_type,
            return_strong,
            return_wrapper,
            body,
            is_generator,
        })
    }

    fn parse_function_descriptors(
        &mut self,
    ) -> Result<Vec<crate::ast::FunctionDescriptor>, ParseError> {
        let mut descriptors = Vec::new();
        let mut seen = std::collections::HashSet::new();
        loop {
            self.skip_newlines();
            if !matches!(
                self.tokens.get(self.pos).map(|token| token.kind),
                Some(TokenKind::Identifier | TokenKind::KwOutside)
            ) || !matches!(
                self.tokens.get(self.pos + 1).map(|token| token.kind),
                Some(TokenKind::LParen | TokenKind::LBrace)
            ) {
                break;
            }
            let name = self.advance().value;
            if !matches!(name.as_str(), "outside" | "display_as" | "cancel_flag") {
                let message = format!("unknown function descriptor `{name}`");
                return Err(self.error(&message));
            }
            if !seen.insert(name.clone()) {
                let message = format!("duplicate function descriptor `{name}`");
                return Err(self.error(&message));
            }
            if name == "cancel_flag" {
                self.expect(
                    TokenKind::LBrace,
                    "cancel_flag requires macro syntax: cancel_flag{name}",
                )?;
                self.skip_newlines();
                let token = self.expect(
                    TokenKind::Identifier,
                    "cancel_flag requires one binding name",
                )?;
                let binding = Expr::at(token.line, token.column, ExprKind::Var(token.value));
                self.skip_newlines();
                self.expect(
                    TokenKind::RBrace,
                    "expected '}' after cancel_flag binding name",
                )?;
                descriptors.push(crate::ast::FunctionDescriptor {
                    name,
                    args: vec![binding],
                });
                continue;
            }
            self.expect(TokenKind::LParen, "expected '(' after function descriptor")?;
            self.skip_newlines();
            let mut args = Vec::new();
            if !self.check(TokenKind::RParen) {
                args.push(self.parse_expr()?);
                while self.match_kind(TokenKind::Comma) {
                    self.skip_newlines();
                    if self.check(TokenKind::RParen) {
                        break;
                    }
                    args.push(self.parse_expr()?);
                }
            }
            self.skip_newlines();
            self.expect(TokenKind::RParen, "expected ')' after function descriptor")?;
            if args.len() != 1 {
                let message = format!("function descriptor `{name}` expects 1 argument");
                return Err(self.error(&message));
            }
            descriptors.push(crate::ast::FunctionDescriptor { name, args });
        }
        Ok(descriptors)
    }

    fn parse_protocol_decl(&mut self, visibility: Visibility) -> Result<Stmt, ParseError> {
        let name = self
            .expect(TokenKind::Identifier, "expected protocol name")?
            .value;
        self.expect(TokenKind::LBrace, "expected '{' after protocol name")?;
        let mut members = Vec::new();
        self.skip_newlines();
        while !self.check(TokenKind::RBrace) && !self.is_at_end() {
            members.push(self.parse_protocol_member()?);
            self.skip_newlines();
        }
        self.expect(TokenKind::RBrace, "expected '}' after protocol body")?;
        Ok(Stmt::ProtocolDecl {
            visibility,
            name,
            members,
        })
    }

    fn parse_protocol_member(&mut self) -> Result<ProtocolMember, ParseError> {
        if self.match_kind(TokenKind::KwFunc) {
            let method_name = self
                .expect(TokenKind::Identifier, "expected protocol method name")?
                .value;
            self.expect(TokenKind::LParen, "expected '('")?;
            let params = self.parse_param_list()?;
            self.skip_newlines();
            self.expect(TokenKind::RParen, "expected ')'")?;
            let (return_type, return_strong, return_wrapper) = self.parse_optional_return()?;
            if return_wrapper.is_some() {
                return Err(self.error("protocol signatures cannot transform return values"));
            }
            let body = self.parse_block()?;
            if !Self::is_empty_protocol_body(&body) {
                return Err(self.error("protocol method body must be empty"));
            }
            return Ok(ProtocolMember::Method {
                name: method_name,
                params,
                return_type,
                return_strong,
            });
        }
        let mutable = if self.match_kind(TokenKind::KwVar) {
            true
        } else {
            self.expect(
                TokenKind::KwLet,
                "expected 'func', 'var', or 'let' in protocol",
            )?;
            false
        };
        let field_name = self
            .expect(TokenKind::Identifier, "expected field name")?
            .value;
        let (type_expr, type_strong) = self.parse_optional_type()?;
        Ok(ProtocolMember::Field {
            name: field_name,
            mutable,
            type_expr,
            type_strong,
        })
    }

    fn is_empty_protocol_body(body: &Block) -> bool {
        body.is_empty()
            || body.iter().all(|s| match &s.stmt {
                Stmt::Block(b) => Self::is_empty_protocol_body(b),
                _ => false,
            })
    }

    /// `macro name(tokens) { body }` / `const macro name(tokens) { body }`。
    /// 参数必须恰好 1 个（token 串），不带类型注解。
    fn parse_macro_decl(
        &mut self,
        visibility: Visibility,
        is_const: bool,
    ) -> Result<Stmt, ParseError> {
        let name = self
            .expect(TokenKind::Identifier, "expected macro name")?
            .value;
        self.expect(TokenKind::LParen, "expected '('")?;
        let param_name = if self.check(TokenKind::RParen) {
            String::new()
        } else {
            let first = self
                .expect(TokenKind::Identifier, "expected macro parameter name")?
                .value;
            if self.match_kind(TokenKind::Comma) {
                return Err(self.error("宏必须恰好声明 1 个参数（token 串）"));
            }
            first
        };
        self.expect(TokenKind::RParen, "expected ')'")?;
        let body = self.parse_block()?;
        Ok(Stmt::MacroDecl {
            visibility,
            is_const,
            name,
            param_name,
            body,
        })
    }

    /// 逗号分隔列表，允许尾逗号；在 `end` token 处结束。
    fn parse_comma_list_until<T>(
        &mut self,
        end: TokenKind,
        parse_item: fn(&mut Self) -> Result<T, ParseError>,
    ) -> Result<Vec<T>, ParseError> {
        self.skip_newlines();
        if self.check(end) {
            return Ok(Vec::new());
        }
        let mut items = vec![parse_item(self)?];
        while self.match_kind(TokenKind::Comma) {
            self.skip_newlines();
            if self.check(end) {
                break;
            }
            items.push(parse_item(self)?);
        }
        // 无尾逗号时也跳过换行，允许右括号/结束符落在下一行。
        self.skip_newlines();
        Ok(items)
    }

    fn parse_friend_func_decl(&mut self, visibility: Visibility) -> Result<Stmt, ParseError> {
        self.expect(TokenKind::KwFunc, "expected 'func' after friend")?;
        let name = self
            .expect(TokenKind::Identifier, "expected friend func name")?
            .value;
        if self.check(TokenKind::LParen) {
            self.expect(TokenKind::LParen, "expected '('")?;
            let params = self.parse_param_list()?;
            self.skip_newlines();
            self.expect(TokenKind::RParen, "expected ')'")?;
            let (return_type, return_strong, return_wrapper) = self.parse_optional_return()?;
            let body = self.parse_block()?;
            Ok(Stmt::FriendFuncDecl {
                visibility,
                name,
                params: Some(params),
                return_type,
                return_strong,
                return_wrapper,
                body: Some(body),
            })
        } else {
            Ok(Stmt::FriendFuncDecl {
                visibility,
                name,
                params: None,
                return_type: None,
                return_strong: false,
                return_wrapper: None,
                body: None,
            })
        }
    }

    /// `quote (hyg...) with(ph...) { body }` 与
    /// `quote_token (hyg...) with(ph...) { body }`。
    /// 卫生名与占位符均只声明名字；同名出现在两个列表是编译错误。
    fn parse_quote_expr(&mut self) -> Result<Expr, ParseError> {
        let loc = self.loc_here();
        let is_token = self.current().value == "quote_token";
        self.advance(); // quote / quote_token 关键字（quote_token 按标识符扫描）
        let hygienic_list = self.parse_quote_name_list(false)?;
        let placeholder_list = self.parse_quote_name_list(true)?;
        let hygienic: Vec<String> = hygienic_list.iter().map(|(n, _)| n.clone()).collect();
        let placeholders: Vec<String> = placeholder_list.iter().map(|(n, _)| n.clone()).collect();
        for name in &hygienic {
            if placeholders.contains(name) {
                return Err(self.error(&format!("quote 的卫生名与 with 占位符不得同名：{name}")));
            }
        }
        let body_start = self.pos;
        let body = self.parse_block()?;
        let kind = if is_token {
            // 捕获体内原始 token 串：`{`（body_start）与收括号（parse_block 消费的最后
            // 一个 token）之间的全部 token。
            let tokens: Vec<Token> = self.tokens[body_start + 1..self.pos - 1].to_vec();
            ExprKind::QuoteToken {
                hygienic_names: hygienic,
                placeholders,
                body,
                tokens,
            }
        } else {
            ExprKind::Quote {
                hygienic_names: hygienic,
                placeholders,
                body,
            }
        };
        let mut expr = Expr::new(loc, kind);
        // 语法糖：`with(v = e, w)` 中的内联绑定脱糖为 `.bind(v = e, ...)`。
        // 与显式 `.bind` 完全同链路：后写覆盖同名占位符。
        let inline: Vec<CallArg> = placeholder_list
            .into_iter()
            .filter_map(|(name, value)| {
                value.map(|v| CallArg {
                    name: Some(name),
                    is_splat: false,
                    is_kwsplat: false,
                    value: v,
                })
            })
            .collect();
        if !inline.is_empty() {
            let loc = expr.loc;
            let callee = Expr::new(
                loc,
                ExprKind::Member {
                    object: Box::new(expr),
                    field: "bind".into(),
                },
            );
            expr = Expr::new(
                loc,
                ExprKind::Call {
                    callee: Box::new(callee),
                    args: inline,
                },
            );
        }
        Ok(expr)
    }

    /// `(...)` 卫生名列表，或 `with (...)` 占位符列表。均可省略。
    /// with 列表支持语法糖：`name = 表达式` 内联绑定，等价于产物上的
    /// `.bind(name = 表达式)`（§3.4），返回值携带该表达式；卫生名列表
    /// 只允许裸名字，表达式恒为 `None`。
    fn parse_quote_name_list(
        &mut self,
        is_with: bool,
    ) -> Result<Vec<(String, Option<Expr>)>, ParseError> {
        if is_with && !self.match_kind(TokenKind::KwWith) {
            return Ok(Vec::new());
        }
        if !is_with && !self.check(TokenKind::LParen) {
            return Ok(Vec::new());
        }
        self.expect(TokenKind::LParen, "expected '('")?;
        self.skip_newlines();
        let mut names = Vec::new();
        if !self.check(TokenKind::RParen) {
            names.push((
                self.expect(TokenKind::Identifier, "expected name")?.value,
                None,
            ));
            if is_with && self.match_kind(TokenKind::Assign) {
                let value = self.parse_expr()?;
                let last = names.last_mut().expect("just pushed");
                last.1 = Some(value);
            }
            while self.match_kind(TokenKind::Comma) {
                self.skip_newlines();
                names.push((
                    self.expect(TokenKind::Identifier, "expected name")?.value,
                    None,
                ));
                if is_with && self.match_kind(TokenKind::Assign) {
                    let value = self.parse_expr()?;
                    let last = names.last_mut().expect("just pushed");
                    last.1 = Some(value);
                }
            }
        }
        self.skip_newlines();
        self.expect(TokenKind::RParen, "expected ')'")?;
        Ok(names)
    }

    fn parse_optional_return(&mut self) -> Result<(Option<Expr>, bool, Option<Expr>), ParseError> {
        // `-> T` 软返回；`=> T` 强返回；可选 `: Wrap(_)` 包装器（`_` 为返回值洞，先包装再按返回类型检查）。
        let (return_type, return_strong) = if self.match_kind(TokenKind::FatArrow) {
            (Some(self.parse_type_annotation_expr()?), true)
        } else if self.match_kind(TokenKind::Arrow) {
            (Some(self.parse_type_annotation_expr()?), false)
        } else {
            (None, false)
        };
        let return_wrapper = if self.match_kind(TokenKind::Colon) {
            let prev = self.allow_placeholder;
            self.allow_placeholder = true;
            let wrapper = self.parse_postfix_no_macro()?;
            self.allow_placeholder = prev;
            // 有意的占位符：该节点只用于 fill_placeholders 的内部替换，
            // 不会进入 AST/诊断，因此 0:1 不违反「用户可见节点带绝对 loc」。
            let repl = Expr::at(0, 1, ExprKind::Var(RET_WRAPPER_VAL.into()));
            Some(fill_placeholders(&wrapper, &repl))
        } else {
            None
        };
        Ok((return_type, return_strong, return_wrapper))
    }

    fn parse_param_list(&mut self) -> Result<Vec<FuncParam>, ParseError> {
        self.skip_newlines();
        if self.check(TokenKind::RParen) {
            return Ok(Vec::new());
        }
        let mut params = vec![self.parse_param()?];
        while self.match_kind(TokenKind::Comma) {
            self.skip_newlines();
            if self.check(TokenKind::RParen) {
                break;
            }
            params.push(self.parse_param()?);
        }
        self.validate_param_list(&params)?;
        Ok(params)
    }

    fn validate_param_list(&self, params: &[FuncParam]) -> Result<(), ParseError> {
        let mut seen_default = false;
        let mut seen_var = false;
        let mut seen_kwvar = false;
        for p in params {
            if p.is_kwvariadic {
                if seen_kwvar {
                    return Err(self.error("duplicate **kwargs parameter"));
                }
                seen_kwvar = true;
                continue;
            }
            if seen_kwvar {
                return Err(self.error("parameter after **kwargs"));
            }
            if p.is_variadic {
                if seen_var {
                    return Err(self.error("duplicate *args parameter"));
                }
                seen_var = true;
                continue;
            }
            if seen_var {
                return Err(self.error("positional parameter after *args"));
            }
            if p.default_expr.is_some() {
                seen_default = true;
            } else if seen_default {
                return Err(self.error("non-default parameter follows parameter with default"));
            }
        }
        Ok(())
    }

    fn parse_param(&mut self) -> Result<FuncParam, ParseError> {
        let is_kwvariadic = self.match_kind(TokenKind::StarStar);
        let is_variadic = if is_kwvariadic {
            false
        } else {
            self.match_kind(TokenKind::Star)
        };
        let implicit = if self.check(TokenKind::Identifier) && self.current().value == "implicit" {
            self.advance();
            true
        } else {
            false
        };
        let pattern = if matches!(
            self.current().kind,
            TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace | TokenKind::Placeholder
        ) {
            Some(self.parse_destruct_pattern()?)
        } else {
            None
        };
        let name = if pattern.is_some() {
            format!("__pattern_param_{}", self.pos)
        } else {
            self.expect(TokenKind::Identifier, "expected parameter name")?
                .value
        };
        let (type_expr, type_strong) = self.parse_optional_type()?;
        let default_expr = if !is_variadic && !is_kwvariadic && self.match_kind(TokenKind::Assign) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        if (is_variadic || is_kwvariadic) && default_expr.is_some() {
            return Err(self.error("*args/**kwargs cannot have defaults"));
        }
        if implicit && type_expr.is_none() {
            return Err(self.error("implicit parameter requires a type annotation"));
        }
        Ok(FuncParam {
            name,
            pattern,
            is_variadic,
            is_kwvariadic,
            implicit,
            type_expr,
            type_strong,
            default_expr,
        })
    }

    fn parse_block(&mut self) -> Result<Block, ParseError> {
        // 需要块的位置：`...` ≡ 空块 `{}`。catch 模式等不走这里，故不会误展开。
        let saved = self.pos;
        self.skip_newlines();
        if self.match_kind(TokenKind::Ellipsis) {
            return Ok(Block::new());
        }
        self.pos = saved;
        self.parse_block_inner()
    }

    fn parse_block_inner(&mut self) -> Result<Block, ParseError> {
        let prev_placeholder = self.allow_placeholder;
        self.allow_placeholder = false;
        self.expect(TokenKind::LBrace, "expected '{'")?;
        self.brace_depth += 1;
        let mut stmts = Vec::new();
        self.skip_newlines_only();
        while !self.check(TokenKind::RBrace) && !self.is_at_end() {
            stmts.push(self.parse_stmt()?);
            self.skip_newlines_only();
        }
        self.expect(TokenKind::RBrace, "expected '}'")?;
        self.brace_depth -= 1;
        self.allow_placeholder = prev_placeholder;
        Ok(stmts)
    }

    fn parse_if_paren_cond(&mut self) -> Result<Expr, ParseError> {
        self.expect(TokenKind::LParen, "expected '(' after if")?;
        let cond = self.parse_expr()?;
        self.expect(TokenKind::RParen, "expected ')'")?;
        Ok(cond)
    }

    /// 块体：`{ ... }`，或单语句体（如 `if (c) b` / `for (x in xs) body`，
    /// 供 quote 模板中的占位符语句使用）。
    fn parse_body_block(&mut self) -> Result<Block, ParseError> {
        if self.check_block_start() {
            self.parse_block()
        } else {
            Ok(vec![self.parse_stmt()?])
        }
    }

    fn parse_if(&mut self) -> Result<Stmt, ParseError> {
        self.expect(TokenKind::KwIf, "expected 'if'")?;
        let cond = self.parse_if_paren_cond()?;
        let then_block = self.parse_body_block()?;
        let mut elifs = Vec::new();
        loop {
            if self.match_kind(TokenKind::KwElif) {
                elifs.push((self.parse_if_paren_cond()?, self.parse_body_block()?));
                continue;
            }
            if self.match_kind(TokenKind::KwElse) {
                if self.match_kind(TokenKind::KwIf) {
                    elifs.push((self.parse_if_paren_cond()?, self.parse_body_block()?));
                    continue;
                }
                return Ok(Stmt::If {
                    cond,
                    then_block,
                    elifs,
                    else_block: Some(self.parse_body_block()?),
                });
            }
            break;
        }
        Ok(Stmt::If {
            cond,
            then_block,
            elifs,
            else_block: None,
        })
    }

    fn parse_for_items_in_parens(&mut self) -> Result<Vec<ForItem>, ParseError> {
        self.expect(TokenKind::LParen, "expected '(' after for")?;
        let mut items = Vec::new();
        loop {
            let pattern = self.parse_destruct_pattern()?;
            let (name, pattern) = match pattern {
                DestructPattern::Name(name) => (name, None),
                DestructPattern::Discard => ("_".into(), None),
                pattern => (format!("__pattern_for_{}", self.pos), Some(pattern)),
            };
            self.expect(TokenKind::KwIn, "expected 'in'")?;
            let iterable = self.parse_expr()?;
            items.push(ForItem {
                name,
                pattern,
                iterable,
            });
            if !self.match_kind(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RParen, "expected ')'")?;
        Ok(items)
    }

    fn parse_for(&mut self, label: Option<String>) -> Result<Stmt, ParseError> {
        let items = self.parse_for_items_in_parens()?;
        let body = self.parse_body_block()?;
        let else_block = if self.match_kind(TokenKind::KwElse) {
            Some(self.parse_block()?)
        } else {
            None
        };
        Ok(Stmt::For {
            label,
            items,
            body,
            else_block,
        })
    }

    /// `par { expr; expr; ... }`：块内仅允许表达式语句。
    fn parse_par_block_exprs(&mut self) -> Result<Vec<Expr>, ParseError> {
        self.expect(TokenKind::LBrace, "expected '{' after par")?;
        self.brace_depth += 1;
        let mut exprs = Vec::new();
        self.skip_newlines();
        while !self.check(TokenKind::RBrace) && !self.is_at_end() {
            let located = self.parse_stmt()?;
            match located.stmt {
                Stmt::Expr(e) => exprs.push(e),
                Stmt::Comment { .. } => {}
                _ => {
                    return Err(self.error(
                        "par block only allows expression statements (e.g. par { f(); g() })",
                    ))
                }
            }
            self.skip_newlines();
        }
        self.expect(TokenKind::RBrace, "expected '}' after par block")?;
        self.brace_depth -= 1;
        if exprs.is_empty() {
            return Err(self.error("par block requires at least one expression"));
        }
        Ok(exprs)
    }

    fn parse_try(&mut self) -> Result<Stmt, ParseError> {
        let body = self.parse_block()?;
        let mut catches = Vec::new();
        while self.match_kind(TokenKind::KwCatch) {
            self.expect(TokenKind::LParen, "expected '(' after catch")?;
            // `catch (...)` 通配；`catch (e)` / `catch (e: T)` / `catch (e: ...)` 绑定。
            let pattern = if self.match_kind(TokenKind::Ellipsis) {
                CatchPattern::Wildcard
            } else if self.match_kind(TokenKind::Placeholder) {
                return Err(self.error(
                    "'_' only valid in pipeline step or return wrapper; use '...' for catch wildcard",
                ));
            } else if self.check(TokenKind::Identifier) {
                let name = self.advance().value;
                let type_name = if self.match_kind(TokenKind::Colon) {
                    if self.match_kind(TokenKind::Ellipsis) {
                        None
                    } else if self.match_kind(TokenKind::Placeholder) {
                        return Err(self.error(
                            "'_' only valid in pipeline step or return wrapper; use '...' to omit catch type",
                        ));
                    } else {
                        Some(
                            self.expect(TokenKind::Identifier, "expected type name")?
                                .value,
                        )
                    }
                } else {
                    None
                };
                CatchPattern::Bind { name, type_name }
            } else {
                return Err(self.error("expected catch pattern"));
            };
            self.expect(TokenKind::RParen, "expected ')'")?;
            catches.push(CatchClause {
                pattern,
                body: self.parse_block()?,
            });
        }
        let else_block = if self.match_kind(TokenKind::KwElse) {
            Some(self.parse_block()?)
        } else {
            None
        };
        Ok(Stmt::Try {
            body,
            catches,
            else_block,
        })
    }

    fn parse_match(&mut self) -> Result<Stmt, ParseError> {
        self.expect(TokenKind::LParen, "expected '(' after match")?;
        let subject = self.parse_expr()?;
        self.expect(TokenKind::RParen, "expected ')' after match subject")?;
        self.expect(TokenKind::LBrace, "expected '{' after match")?;
        let mut cases = Vec::new();
        self.skip_newlines();
        let mut else_block = None;
        while !self.check(TokenKind::RBrace) && !self.is_at_end() {
            if self.match_kind(TokenKind::KwCase) {
                let pattern = self.parse_pattern()?;
                let body = self.parse_block()?;
                cases.push(MatchCase { pattern, body });
                self.skip_newlines();
            } else if self.match_kind(TokenKind::KwElse) {
                else_block = Some(self.parse_block()?);
                self.skip_newlines();
            } else {
                return Err(self.error("expected 'case' or 'else' in match"));
            }
        }
        self.expect(TokenKind::RBrace, "expected '}' after match cases")?;
        if else_block.is_none() && self.match_kind(TokenKind::KwElse) {
            else_block = Some(self.parse_block()?);
        }
        Ok(Stmt::Match {
            subject,
            cases,
            else_block,
        })
    }

    fn parse_pattern(&mut self) -> Result<Pattern, ParseError> {
        let first = self.parse_pattern_unit()?;
        let mut alts = vec![first];
        while self.match_kind(TokenKind::Bar) {
            alts.push(self.parse_pattern_unit()?);
        }
        if alts.len() == 1 {
            Ok(alts.into_iter().next().unwrap())
        } else {
            Ok(Pattern::Or(alts))
        }
    }

    fn parse_pattern_unit(&mut self) -> Result<Pattern, ParseError> {
        if self.check(TokenKind::LBrace) {
            return Ok(Pattern::Destruct(self.parse_destruct_pattern()?));
        }
        if self.check(TokenKind::LBracket) || self.check(TokenKind::LParen) {
            let start = self.pos;
            if let Ok(pattern) = self.parse_destruct_pattern() {
                let is_list = matches!(pattern, DestructPattern::List(_));
                let has_rest = match &pattern {
                    DestructPattern::Tuple(items) => items.iter().any(|item| {
                        matches!(item, DestructElem::Rest(_) | DestructElem::RestDiscard)
                    }),
                    _ => false,
                };
                if is_list || has_rest {
                    return Ok(Pattern::Destruct(pattern));
                }
            }
            self.pos = start;
        }
        if self.match_kind(TokenKind::LBracket) {
            let mut elems = Vec::new();
            self.skip_newlines();
            while !self.check(TokenKind::RBracket) && !self.is_at_end() {
                elems.push(self.parse_pattern_elem()?);
                if !self.match_kind(TokenKind::Comma) {
                    break;
                }
                self.skip_newlines();
            }
            self.skip_newlines();
            self.expect(TokenKind::RBracket, "expected ']' in list pattern")?;
            return Ok(Pattern::List(elems));
        }
        if self.check(TokenKind::Identifier) {
            let name = self.current().value.clone();
            // Constructor arguments are patterns, not ordinary call expressions:
            // e.g. Box([head, *tail]) and Some({ x = value }).
            let start = self.pos;
            let mut constructor = self.advance().value;
            while self.check(TokenKind::Dot)
                && self.tokens.get(self.pos + 1).map(|token| token.kind)
                    == Some(TokenKind::Identifier)
            {
                self.advance();
                constructor.push('.');
                constructor.push_str(&self.advance().value);
            }
            if self.match_kind(TokenKind::LParen) {
                let mut args = Vec::new();
                self.skip_newlines();
                while !self.check(TokenKind::RParen) && !self.is_at_end() {
                    args.push(match self.parse_pattern_elem()? {
                        PatternElem::Bind(name) => Pattern::Bind(name),
                        PatternElem::Nested(pattern) => pattern,
                        PatternElem::Value(value) => Pattern::Value(value),
                    });
                    self.skip_newlines();
                    if !self.match_kind(TokenKind::Comma) {
                        break;
                    }
                    self.skip_newlines();
                }
                self.expect(TokenKind::RParen, "expected ')' in constructor pattern")?;
                return Ok(Pattern::Call {
                    type_name: constructor,
                    args,
                });
            }
            self.pos = start;
            if self.tokens.get(self.pos + 1).map(|t| t.kind) == Some(TokenKind::LBrace) {
                self.advance();
                self.advance();
                let mut fields = Vec::new();
                self.skip_newlines();
                while !self.check(TokenKind::RBrace) && !self.is_at_end() {
                    fields.push(
                        self.expect(TokenKind::Identifier, "expected struct field in pattern")?
                            .value,
                    );
                    if !self.match_kind(TokenKind::Comma) {
                        break;
                    }
                    self.skip_newlines();
                }
                self.skip_newlines();
                self.expect(TokenKind::RBrace, "expected '}' in struct pattern")?;
                return Ok(Pattern::Struct {
                    type_name: name,
                    fields,
                });
            }
            if matches!(
                self.tokens.get(self.pos + 1).map(|t| t.kind),
                Some(TokenKind::LParen | TokenKind::Dot)
            ) {
                let expr = self.parse_postfix_no_macro()?;
                return expr_to_pattern(expr);
            }
            // 裸名字：值比较（与当前绑定比较），不是字段 Bind。
            self.advance();
            return Ok(Pattern::Value(Box::new(Expr::new(
                self.loc_here(),
                ExprKind::Var(name),
            ))));
        }
        if self.match_kind(TokenKind::LParen) {
            self.skip_newlines();
            if self.match_kind(TokenKind::RParen) {
                return Ok(Pattern::Tuple(vec![]));
            }
            let mut elems = Vec::new();
            let mut saw_comma = false;
            loop {
                elems.push(self.parse_pattern_elem()?);
                self.skip_newlines();
                if !self.match_kind(TokenKind::Comma) {
                    break;
                }
                saw_comma = true;
                self.skip_newlines();
                if self.check(TokenKind::RParen) {
                    break;
                }
            }
            self.skip_newlines();
            self.expect(TokenKind::RParen, "expected ')' in tuple pattern")?;
            // 单元素无逗号：`(x)` 仍按值模式（与表达式一致）；`(x,)` 为一元组。
            if elems.len() == 1 && !saw_comma {
                match elems.into_iter().next().unwrap() {
                    PatternElem::Bind(name) => {
                        return Ok(Pattern::Value(Box::new(Expr::new(
                            self.loc_here(),
                            ExprKind::Var(name),
                        ))));
                    }
                    PatternElem::Nested(p) => return Ok(p),
                    PatternElem::Value(e) => return Ok(Pattern::Value(e)),
                }
            }
            return Ok(Pattern::Tuple(elems));
        }
        Err(self.error("expected match pattern"))
    }

    fn parse_pattern_elem(&mut self) -> Result<PatternElem, ParseError> {
        if self.check(TokenKind::LBracket)
            || self.check(TokenKind::LBrace)
            || (self.check(TokenKind::Identifier)
                && self.tokens.get(self.pos + 1).map(|t| t.kind) == Some(TokenKind::LBrace))
            || self.check(TokenKind::LParen)
        {
            return Ok(PatternElem::Nested(self.parse_pattern_unit()?));
        }
        // 点访问 / 调用（`Color.Green`、`Some(1)`）：按值/构造模式解析，而非 Bind。
        if self.check(TokenKind::Identifier)
            && matches!(
                self.tokens.get(self.pos + 1).map(|t| t.kind),
                Some(TokenKind::Dot | TokenKind::LParen)
            )
        {
            return match self.parse_pattern_unit()? {
                Pattern::Value(e) => Ok(PatternElem::Value(e)),
                p => Ok(PatternElem::Nested(p)),
            };
        }
        if self.check(TokenKind::Identifier) {
            return Ok(PatternElem::Bind(self.advance().value));
        }
        let expr = self.parse_expr()?;
        Ok(PatternElem::Value(Box::new(expr)))
    }

    fn parse_enum(&mut self, visibility: Visibility) -> Result<Stmt, ParseError> {
        let name = self
            .expect(TokenKind::Identifier, "expected enum name")?
            .value;
        self.expect(TokenKind::LBrace, "expected '{' after enum name")?;
        let mut members = Vec::new();
        let mut methods = Vec::new();
        self.skip_newlines();
        while !self.check(TokenKind::RBrace) && !self.is_at_end() {
            if self.match_kind(TokenKind::KwFunc) {
                let mname = self
                    .expect(TokenKind::Identifier, "expected enum method name")?
                    .value;
                self.expect(TokenKind::LParen, "expected '('")?;
                let params = self.parse_param_list()?;
                self.skip_newlines();
                self.expect(TokenKind::RParen, "expected ')'")?;
                let body = self.parse_block()?;
                methods.push(EnumMethodDecl {
                    name: mname,
                    params,
                    body,
                });
            } else {
                let mname = self
                    .expect(TokenKind::Identifier, "expected enum member name")?
                    .value;
                let value = if self.match_kind(TokenKind::Assign) {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                members.push(EnumMemberDecl { name: mname, value });
            }
            self.skip_newlines();
        }
        self.expect(TokenKind::RBrace, "expected '}' after enum body")?;
        Ok(Stmt::EnumDecl {
            visibility,
            name,
            members,
            methods,
        })
    }

    fn parse_variant(&mut self, visibility: Visibility) -> Result<Stmt, ParseError> {
        let name = self
            .expect(TokenKind::Identifier, "expected variant name")?
            .value;
        let type_params = if self.match_kind(TokenKind::LBracket) {
            let params = self.parse_type_param_list()?;
            self.expect(TokenKind::RBracket, "expected ']' after type params")?;
            params
        } else {
            Vec::new()
        };
        self.expect(TokenKind::LBrace, "expected '{' after variant name")?;
        let mut cases = Vec::new();
        self.skip_newlines();
        while !self.check(TokenKind::RBrace) && !self.is_at_end() {
            cases.push(self.parse_variant_case()?);
            self.skip_newlines();
        }
        self.expect(TokenKind::RBrace, "expected '}' after variant body")?;
        Ok(Stmt::VariantDecl {
            visibility,
            name,
            type_params,
            cases,
        })
    }

    fn parse_variant_case(&mut self) -> Result<VariantCaseDecl, ParseError> {
        if self.match_kind(TokenKind::KwTyped) {
            let case_name = self
                .expect(TokenKind::Identifier, "expected case name")?
                .value;
            self.expect(TokenKind::LParen, "expected '(' after case name")?;
            let fields = self.parse_variant_field_list()?;
            self.expect(TokenKind::RParen, "expected ')' after case fields")?;
            return Ok(VariantCaseDecl {
                name: case_name,
                fields,
            });
        }
        let case_name = self
            .expect(TokenKind::Identifier, "expected case name")?
            .value;
        self.expect(TokenKind::Assign, "expected '=' in variant case")?;
        // `Case = struct { let x }` 与 `Case = typed struct { x: T }` 都合法；
        // 不强制 typed——载荷形状就是一个 struct 声明体。
        let typed = self.match_kind(TokenKind::KwTyped);
        self.expect(
            TokenKind::KwStruct,
            "expected 'struct' or 'typed struct' after '='",
        )?;
        self.expect(TokenKind::LBrace, "expected '{' after struct")?;
        let fields = if typed {
            self.parse_variant_field_list_in_brace()?
        } else {
            self.parse_struct_field_list_in_brace()?
        };
        Ok(VariantCaseDecl {
            name: case_name,
            fields,
        })
    }

    fn parse_variant_field(&mut self) -> Result<StructField, ParseError> {
        let fname = self
            .expect(TokenKind::Identifier, "expected field name")?
            .value;
        let (type_expr, type_strong) = self.parse_optional_type()?;
        Ok(StructField {
            mutable: false,
            name: fname,
            type_expr,
            type_strong,
            default_expr: None,
        })
    }

    fn parse_variant_field_list(&mut self) -> Result<Vec<StructField>, ParseError> {
        self.parse_comma_list_until(TokenKind::RParen, Self::parse_variant_field)
    }

    fn parse_variant_field_list_in_brace(&mut self) -> Result<Vec<StructField>, ParseError> {
        self.skip_newlines();
        let mut fields = Vec::new();
        while !self.check(TokenKind::RBrace) && !self.is_at_end() {
            fields.push(self.parse_variant_field()?);
            self.skip_newlines();
        }
        self.expect(TokenKind::RBrace, "expected '}' after case struct fields")?;
        Ok(fields)
    }

    /// 普通 struct 字段体：`let`/`var` 名 [类型] [= 默认值]，供 variant case 与命名 struct 共用。
    fn parse_struct_field_list_in_brace(&mut self) -> Result<Vec<StructField>, ParseError> {
        self.skip_newlines();
        let mut fields = Vec::new();
        while !self.check(TokenKind::RBrace) && !self.is_at_end() {
            let mutable = self.match_kind(TokenKind::KwVar);
            if !mutable {
                self.expect(TokenKind::KwLet, "expected let/var field")?;
            }
            let fname = self
                .expect(TokenKind::Identifier, "expected field name")?
                .value;
            let (type_expr, type_strong) = self.parse_optional_type()?;
            let default_expr = if self.match_kind(TokenKind::Assign) {
                Some(self.parse_expr()?)
            } else {
                None
            };
            fields.push(StructField {
                mutable,
                name: fname,
                type_expr,
                type_strong,
                default_expr,
            });
            self.skip_newlines();
        }
        self.expect(TokenKind::RBrace, "expected '}' after case struct fields")?;
        Ok(fields)
    }

    fn parse_struct(&mut self, visibility: Visibility, typed: bool) -> Result<Stmt, ParseError> {
        let name = self
            .expect(TokenKind::Identifier, "expected struct name")?
            .value;
        let type_params = if self.match_kind(TokenKind::LBracket) {
            let params = self.parse_type_param_list()?;
            self.expect(TokenKind::RBracket, "expected ']' after type params")?;
            params
        } else {
            Vec::new()
        };
        let base = if self.match_kind(TokenKind::Colon) {
            Some(
                self.expect(TokenKind::Identifier, "expected base type")?
                    .value,
            )
        } else {
            None
        };
        self.expect(TokenKind::LBrace, "expected '{'")?;
        let mut fields = Vec::new();
        let mut methods = Vec::new();
        self.skip_newlines();
        while !self.check(TokenKind::RBrace) {
            if self.match_kind(TokenKind::KwFunc) {
                let mname = self
                    .expect(TokenKind::Identifier, "expected method name")?
                    .value;
                self.expect(TokenKind::LParen, "expected '('")?;
                let params = self.parse_param_list()?;
                self.skip_newlines();
                self.expect(TokenKind::RParen, "expected ')'")?;
                let outside = self.match_kind(TokenKind::KwOutside);
                let overload = self.match_kind(TokenKind::KwOverload);
                let (return_type, return_strong, return_wrapper) = self.parse_optional_return()?;
                let body = self.parse_block()?;
                methods.push(StructMethod {
                    name: mname,
                    params,
                    outside,
                    overload,
                    return_type,
                    return_strong,
                    return_wrapper,
                    body,
                });
            } else {
                let mutable = self.match_kind(TokenKind::KwVar);
                if !mutable {
                    self.expect(TokenKind::KwLet, "expected let/var field")?;
                }
                let fname = self
                    .expect(TokenKind::Identifier, "expected field name")?
                    .value;
                let (type_expr, type_strong) = self.parse_optional_type()?;
                let default_expr = if self.match_kind(TokenKind::Assign) {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                fields.push(StructField {
                    mutable,
                    name: fname,
                    type_expr,
                    type_strong,
                    default_expr,
                });
            }
            self.skip_newlines();
        }
        self.expect(TokenKind::RBrace, "expected '}'")?;
        let layout = if self.match_kind(TokenKind::Colon) {
            Some(self.parse_type_annotation_expr()?)
        } else {
            None
        };
        Ok(Stmt::StructDecl {
            visibility,
            typed,
            name,
            type_params,
            base,
            fields,
            methods,
            layout,
        })
    }

    fn parse_import(&mut self) -> Result<Stmt, ParseError> {
        let (path, path_is_string) = if self.check(TokenKind::StringLiteral) {
            let tok = self.advance();
            (tok.value, true)
        } else {
            (self.parse_qualified_name()?.join("."), false)
        };
        let alias = if self.match_kind(TokenKind::KwAs) {
            Some(
                self.expect(TokenKind::Identifier, "expected alias after 'as'")?
                    .value,
            )
        } else {
            None
        };
        Ok(Stmt::Import {
            path,
            path_is_string,
            alias,
        })
    }

    fn parse_use(&mut self) -> Result<Stmt, ParseError> {
        let module = if self.check(TokenKind::StringLiteral) {
            let tok = self.advance();
            let mut attrs = Vec::new();
            while self.match_kind(TokenKind::Dot) {
                if self.check(TokenKind::LBrace) {
                    break;
                }
                attrs.push(self.parse_member_name()?);
            }
            ModuleRef::FilePath {
                path: tok.value,
                attrs,
            }
        } else {
            let mut module_path = vec![
                self.expect(TokenKind::Identifier, "expected module name in use")?
                    .value,
            ];
            while self.match_kind(TokenKind::Dot) {
                if self.check(TokenKind::LBrace) {
                    break;
                }
                module_path.push(
                    self.expect(
                        TokenKind::Identifier,
                        "expected identifier after '.' in use",
                    )?
                    .value,
                );
            }
            ModuleRef::Qualified(module_path)
        };
        self.expect(TokenKind::LBrace, "expected '{' in use statement")?;
        let items = self.parse_use_list()?;
        self.expect(TokenKind::RBrace, "expected '}' in use statement")?;
        Ok(Stmt::Use { module, items })
    }

    fn parse_qualified_name(&mut self) -> Result<Vec<String>, ParseError> {
        let mut parts = vec![
            self.expect(TokenKind::Identifier, "expected module path")?
                .value,
        ];
        while self.match_kind(TokenKind::Dot) {
            parts.push(
                self.expect(TokenKind::Identifier, "expected identifier in module path")?
                    .value,
            );
        }
        Ok(parts)
    }

    fn parse_use_list(&mut self) -> Result<Vec<UseItem>, ParseError> {
        self.skip_newlines();
        let mut items = vec![self.parse_use_item()?];
        while self.match_kind(TokenKind::Comma) {
            self.skip_newlines();
            if self.check(TokenKind::RBrace) {
                break;
            }
            items.push(self.parse_use_item()?);
        }
        Ok(items)
    }

    fn parse_use_item(&mut self) -> Result<UseItem, ParseError> {
        let name = self.parse_member_name()?;
        let alias = if self.match_kind(TokenKind::KwAs) {
            Some(
                self.expect(TokenKind::Identifier, "expected alias after 'as'")?
                    .value,
            )
        } else {
            None
        };
        Ok(UseItem { name, alias })
    }

    /// 沿文本前进一个绝对位置（处理换行）；用于跳过子源码的前导空白，
    /// 让词法器从子源码首字符的绝对位置起算。
    fn advance_loc(mut loc: SourceLoc, text: &str) -> SourceLoc {
        for ch in text.chars() {
            if ch == '\n' {
                loc.line += 1;
                loc.column = 1;
            } else {
                loc.column += 1;
            }
        }
        loc
    }

    fn parse_fstring(
        loc: SourceLoc,
        raw: &str,
        interp_locs: Vec<(usize, usize)>,
    ) -> Result<Expr, ParseError> {
        let mut parts = Vec::new();
        let mut literal = String::new();
        let mut interp_idx = 0usize;
        let mut i = 0;
        while i < raw.len() {
            let ch = raw[i..].chars().next().unwrap_or('\0');
            if raw[i..].starts_with("{{") {
                literal.push('{');
                i += 2;
            } else if ch == '{' {
                if !literal.is_empty() {
                    parts.push(FStringPart::Text(std::mem::take(&mut literal)));
                }
                // 本插值 `{` 的绝对位置；词法器未记录时（不应发生）退回 f-string 起点。
                let open = interp_locs
                    .get(interp_idx)
                    .copied()
                    .unwrap_or((loc.line, loc.column));
                interp_idx += 1;
                let start = i + 1;
                let end =
                    super::string_literals::interpolation_end(raw, start).map_err(|message| {
                        ParseError::Message {
                            line: open.0,
                            column: open.1,
                            message,
                        }
                    })?;
                let inner = &raw[start..end];
                if let Some((expr_src, spec_src)) = super::string_literals::split_format_spec(inner)
                {
                    if expr_src.trim().is_empty() {
                        return Err(ParseError::Message {
                            line: open.0,
                            column: open.1,
                            message: "empty expression before ':' in f-string".into(),
                        });
                    }
                    // 词法器直接从子源码首字符的绝对位置起算，
                    // 于是 AST 节点 loc 与 ParseError 都无需事后映射。
                    let trimmed = expr_src.trim_start();
                    let base = Self::advance_loc(
                        SourceLoc::new(open.0, open.1 + 1),
                        &expr_src[..expr_src.len() - trimmed.len()],
                    );
                    let expr = Self::parse_expr_at_source(trimmed, base)?;
                    parts.push(FStringPart::Formatted {
                        expr: Box::new(expr),
                        spec: spec_src.trim().to_string(),
                    });
                } else {
                    let trimmed = inner.trim_start();
                    let base = Self::advance_loc(
                        SourceLoc::new(open.0, open.1 + 1),
                        &inner[..inner.len() - trimmed.len()],
                    );
                    let expr = Self::parse_expr_at_source(trimmed, base)?;
                    parts.push(FStringPart::Expr(Box::new(expr)));
                }
                i = end + 1;
            } else if raw[i..].starts_with("}}") {
                literal.push('}');
                i += 2;
            } else {
                literal.push(ch);
                i += ch.len_utf8();
            }
        }
        if !literal.is_empty() {
            parts.push(FStringPart::Text(literal));
        }
        if parts.is_empty() {
            parts.push(FStringPart::Text(String::new()));
        }
        Ok(Expr::new(loc, ExprKind::FString(parts)))
    }

    fn is_expr_start(&self) -> bool {
        matches!(
            self.current().kind,
            TokenKind::NumLiteral
                | TokenKind::StringLiteral
                | TokenKind::FStringLiteral
                | TokenKind::BytesLiteral
                | TokenKind::Identifier
                | TokenKind::KwDo
                | TokenKind::KwQuote
                | TokenKind::LParen
                | TokenKind::LBracket
                | TokenKind::LBrace
                | TokenKind::Minus
                | TokenKind::Bang
                | TokenKind::Tilde
                | TokenKind::KwNot
                | TokenKind::KwMatch
                | TokenKind::KwSelect
                | TokenKind::KwHandle
                | TokenKind::KwGo
                | TokenKind::KwSnap
                | TokenKind::KwAwait
                | TokenKind::KwIf
                | TokenKind::Placeholder
        )
    }

    fn parse_expr(&mut self) -> Result<Expr, ParseError> {
        self.parse_named_assign()
    }

    /// 海象赋值：`name := expr`（右结合于本层；优先级低于三元 / 管道）。
    fn parse_named_assign(&mut self) -> Result<Expr, ParseError> {
        if self.check(TokenKind::Identifier)
            && self.tokens.get(self.pos + 1).map(|t| t.kind) == Some(TokenKind::ColonEq)
        {
            let loc = self.loc_here();
            let name = self.advance().value;
            self.advance(); // :=
            let value = self.parse_named_assign()?;
            return Ok(Expr::new(
                loc,
                ExprKind::NamedAssign {
                    name,
                    value: Box::new(value),
                },
            ));
        }
        self.parse_ternary()
    }

    fn parse_ternary(&mut self) -> Result<Expr, ParseError> {
        if self.check(TokenKind::KwIf) {
            let saved = self.pos;
            let loc = self.loc_here();
            self.advance();
            let cond = self.parse_or()?;
            if self.match_kind(TokenKind::KwThen) {
                let then_expr = self.parse_ternary()?;
                self.expect(
                    TokenKind::KwElse,
                    "expected 'else' in if-then-else expression",
                )?;
                let else_expr = self.parse_ternary()?;
                return Ok(Expr::new(
                    loc,
                    ExprKind::IfThenElse {
                        cond: Box::new(cond),
                        then_expr: Box::new(then_expr),
                        else_expr: Box::new(else_expr),
                    },
                ));
            }
            self.pos = saved;
        }
        self.parse_pipeline()
    }

    fn parse_pipeline(&mut self) -> Result<Expr, ParseError> {
        if !self.parsing_decorator_expr {
            let pos = self.pos;
            let decos = self.parse_decorator_prefix()?;
            if self.check(TokenKind::KwDo) {
                let loc = self.loc_here();
                self.advance();
                let inner = self.parse_do_func_expr(loc)?;
                return Ok(Self::apply_decorators_to_expr(decos, inner));
            }
            if !decos.is_empty() {
                self.pos = pos;
            }
        }
        let mut expr = self.parse_or()?;
        while self.match_kind(TokenKind::Pipe) {
            let prev = self.allow_placeholder;
            self.allow_placeholder = true;
            let right = self.parse_or()?;
            self.allow_placeholder = prev;
            let pipe_name = format!("__pipe_{}", self.next_pipe_id);
            self.next_pipe_id += 1;
            // 脱糖出的变量引用沿用右操作数的位置，避免诊断永远落在 0:1。
            let repl = Expr::new(right.loc, ExprKind::Var(pipe_name.clone()));
            let right = fill_placeholders(&right, &repl);
            let __loc = expr.loc;
            expr = Expr::new(
                __loc,
                ExprKind::Pipeline {
                    left: Box::new(expr),
                    right: Box::new(right),
                    pipe_name,
                },
            );
        }
        Ok(expr)
    }

    fn parse_or(&mut self) -> Result<Expr, ParseError> {
        self.parse_left_assoc_simple(TokenKind::KwOr, BinaryOp::Or, Self::parse_and)
    }

    fn parse_and(&mut self) -> Result<Expr, ParseError> {
        self.parse_left_assoc_simple(TokenKind::KwAnd, BinaryOp::And, Self::parse_not)
    }

    fn parse_not(&mut self) -> Result<Expr, ParseError> {
        if self.check(TokenKind::KwNot) {
            let loc = self.loc_here();
            self.advance();
            return Ok(Expr::new(
                loc,
                ExprKind::Unary {
                    op: UnaryOp::TruthyNot,
                    operand: Box::new(self.parse_not()?),
                },
            ));
        }
        self.parse_membership()
    }

    fn parse_membership(&mut self) -> Result<Expr, ParseError> {
        self.parse_left_assoc_simple(TokenKind::KwIn, BinaryOp::In, Self::parse_is)
    }

    /// 左结合二元：`a OP b OP c`，无跳过换行。
    fn parse_left_assoc_simple(
        &mut self,
        token: TokenKind,
        op: BinaryOp,
        next: fn(&mut Self) -> Result<Expr, ParseError>,
    ) -> Result<Expr, ParseError> {
        let mut expr = next(self)?;
        while self.match_kind(token) {
            let loc = expr.loc;
            let right = next(self)?;
            expr = Expr::new(
                loc,
                ExprKind::Binary {
                    op,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
            );
        }
        Ok(expr)
    }

    fn parse_is(&mut self) -> Result<Expr, ParseError> {
        self.parse_is_ex(true)
    }

    fn parse_is_ex(&mut self, allow_macro: bool) -> Result<Expr, ParseError> {
        let mut expr = self.parse_comparison_ex(allow_macro)?;
        while self.match_kind(TokenKind::KwIs) {
            let neg = self.match_kind(TokenKind::KwNot);
            let right = self.parse_comparison_ex(allow_macro)?;
            {
                let __loc = expr.loc;
                expr = Expr::new(
                    __loc,
                    ExprKind::Binary {
                        op: if neg { BinaryOp::IsNot } else { BinaryOp::Is },
                        left: Box::new(expr),
                        right: Box::new(right),
                    },
                );
            }
        }
        Ok(expr)
    }

    fn parse_comparison_ex(&mut self, allow_macro: bool) -> Result<Expr, ParseError> {
        let mut expr = self.parse_bitor_ex(allow_macro)?;
        loop {
            self.skip_newlines();
            let op = match self.current().kind {
                TokenKind::EqEq => BinaryOp::Eq,
                TokenKind::Ne => BinaryOp::Ne,
                TokenKind::Lt => BinaryOp::Lt,
                TokenKind::Le => BinaryOp::Le,
                TokenKind::Gt => BinaryOp::Gt,
                TokenKind::Ge => BinaryOp::Ge,
                _ => break,
            };
            self.advance();
            {
                let __loc = expr.loc;
                expr = Expr::new(
                    __loc,
                    ExprKind::Binary {
                        op,
                        left: Box::new(expr),
                        right: Box::new(self.parse_bitor_ex(allow_macro)?),
                    },
                );
            }
        }
        Ok(expr)
    }

    /// `|` 按位或（表达式中复用 `TokenKind::Bar`；模式解析不走此层）。
    fn parse_bitor_ex(&mut self, allow_macro: bool) -> Result<Expr, ParseError> {
        self.parse_left_assoc_token_skip_nl(
            TokenKind::Bar,
            BinaryOp::BitOr,
            allow_macro,
            Self::parse_bitxor_ex,
        )
    }

    fn parse_bitxor_ex(&mut self, allow_macro: bool) -> Result<Expr, ParseError> {
        self.parse_left_assoc_token_skip_nl(
            TokenKind::Caret,
            BinaryOp::BitXor,
            allow_macro,
            Self::parse_bitand_ex,
        )
    }

    fn parse_bitand_ex(&mut self, allow_macro: bool) -> Result<Expr, ParseError> {
        self.parse_left_assoc_token_skip_nl(
            TokenKind::Ampersand,
            BinaryOp::BitAnd,
            allow_macro,
            Self::parse_shift_ex,
        )
    }

    /// 左结合二元：跳过换行后匹配单一 token。
    fn parse_left_assoc_token_skip_nl(
        &mut self,
        token: TokenKind,
        op: BinaryOp,
        allow_macro: bool,
        next: fn(&mut Self, bool) -> Result<Expr, ParseError>,
    ) -> Result<Expr, ParseError> {
        let mut expr = next(self, allow_macro)?;
        loop {
            self.skip_newlines();
            if !self.check(token) {
                break;
            }
            self.advance();
            self.skip_newlines();
            let loc = expr.loc;
            let right = next(self, allow_macro)?;
            expr = Expr::new(
                loc,
                ExprKind::Binary {
                    op,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
            );
        }
        Ok(expr)
    }

    fn parse_shift_ex(&mut self, allow_macro: bool) -> Result<Expr, ParseError> {
        let mut expr = self.parse_additive_ex(allow_macro)?;
        loop {
            self.skip_newlines();
            let op = match self.current().kind {
                TokenKind::LtLt => BinaryOp::LShift,
                TokenKind::GtGt => BinaryOp::RShift,
                _ => break,
            };
            self.advance();
            self.skip_newlines();
            {
                let __loc = expr.loc;
                expr = Expr::new(
                    __loc,
                    ExprKind::Binary {
                        op,
                        left: Box::new(expr),
                        right: Box::new(self.parse_additive_ex(allow_macro)?),
                    },
                );
            }
        }
        Ok(expr)
    }

    fn parse_additive_ex(&mut self, allow_macro: bool) -> Result<Expr, ParseError> {
        let mut expr = self.parse_multiplicative_ex(allow_macro)?;
        loop {
            self.skip_newlines();
            let op = match self.current().kind {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            self.advance();
            self.skip_newlines();
            {
                let __loc = expr.loc;
                expr = Expr::new(
                    __loc,
                    ExprKind::Binary {
                        op,
                        left: Box::new(expr),
                        right: Box::new(self.parse_multiplicative_ex(allow_macro)?),
                    },
                );
            }
        }
        Ok(expr)
    }

    fn parse_multiplicative_ex(&mut self, allow_macro: bool) -> Result<Expr, ParseError> {
        let mut expr = self.parse_unary_ex(allow_macro)?;
        loop {
            self.skip_newlines();
            let op = match self.current().kind {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                TokenKind::Percent => BinaryOp::Mod,
                _ => break,
            };
            self.advance();
            self.skip_newlines();
            {
                let __loc = expr.loc;
                expr = Expr::new(
                    __loc,
                    ExprKind::Binary {
                        op,
                        left: Box::new(expr),
                        right: Box::new(self.parse_unary_ex(allow_macro)?),
                    },
                );
            }
        }
        Ok(expr)
    }

    fn parse_unary_ex(&mut self, allow_macro: bool) -> Result<Expr, ParseError> {
        self.skip_newlines();
        if self.check(TokenKind::KwHandle) {
            let loc = self.loc_here();
            self.advance();
            // 捕获比较及以下优先级的运算（含 `1/0`），但紧于 `is`/`and`/`or`：
            // `handle boom() is none` → `(handle boom()) is none`
            // `handle 1/0` → `handle (1/0)`
            let operand = self.parse_comparison_ex(allow_macro)?;
            return Ok(Expr::new(
                loc,
                ExprKind::Handle {
                    operand: Box::new(operand),
                },
            ));
        }
        if self.check(TokenKind::KwGo) {
            let loc = self.loc_here();
            self.advance();
            let operand = self.parse_comparison_ex(allow_macro)?;
            return Ok(Expr::new(
                loc,
                ExprKind::Go {
                    operand: Box::new(operand),
                },
            ));
        }
        if self.check(TokenKind::KwPar) {
            let loc = self.loc_here();
            self.advance();
            self.skip_newlines();
            if self.match_kind(TokenKind::KwFor) {
                let items = self.parse_for_items_in_parens()?;
                let body = self.parse_block()?;
                return Ok(Expr::new(loc, ExprKind::ParFor { items, body }));
            }
            if self.check(TokenKind::LBrace) {
                let exprs = self.parse_par_block_exprs()?;
                return Ok(Expr::new(loc, ExprKind::ParBlock { exprs }));
            }
            return Err(self.error("expected 'for' or '{' after 'par'"));
        }
        if self.check(TokenKind::KwSnap) {
            let loc = self.loc_here();
            self.advance();
            let operand = self.parse_comparison_ex(allow_macro)?;
            return Ok(Expr::new(
                loc,
                ExprKind::Snap {
                    operand: Box::new(operand),
                },
            ));
        }
        if self.check(TokenKind::KwAwait) {
            let loc = self.loc_here();
            self.advance();
            self.skip_newlines();
            if self.check(TokenKind::KwYield) {
                return Err(self
                    .error("'await yield' was removed; use 'suspend' to yield to the scheduler"));
            }
            let operand = self.parse_comparison_ex(allow_macro)?;
            return Ok(Expr::new(
                loc,
                ExprKind::Await {
                    operand: Box::new(operand),
                },
            ));
        }
        if self.check(TokenKind::KwSuspend) {
            let loc = self.loc_here();
            self.advance();
            return Ok(Expr::new(loc, ExprKind::Suspend));
        }
        if self.check(TokenKind::Minus) {
            let loc = self.loc_here();
            self.advance();
            return Ok(Expr::new(
                loc,
                ExprKind::Unary {
                    op: UnaryOp::Neg,
                    operand: Box::new(self.parse_unary_ex(allow_macro)?),
                },
            ));
        }
        if self.check(TokenKind::Bang) {
            let loc = self.loc_here();
            self.advance();
            return Ok(Expr::new(
                loc,
                ExprKind::Unary {
                    op: UnaryOp::Not,
                    operand: Box::new(self.parse_unary_ex(allow_macro)?),
                },
            ));
        }
        if self.check(TokenKind::Tilde) {
            let loc = self.loc_here();
            self.advance();
            return Ok(Expr::new(
                loc,
                ExprKind::Unary {
                    op: UnaryOp::Invert,
                    operand: Box::new(self.parse_unary_ex(allow_macro)?),
                },
            ));
        }
        self.parse_power_ex(allow_macro)
    }

    /// 幂运算：右结合，优先级高于一元以外的二元运算；`-1**2` → `-(1**2)`。
    fn parse_power_ex(&mut self, allow_macro: bool) -> Result<Expr, ParseError> {
        let expr = if allow_macro {
            self.parse_postfix()?
        } else {
            self.parse_postfix_no_macro()?
        };
        self.skip_newlines();
        if !self.match_kind(TokenKind::StarStar) {
            return Ok(expr);
        }
        self.skip_newlines();
        let right = self.parse_unary_ex(allow_macro)?;
        let loc = expr.loc;
        Ok(Expr::new(
            loc,
            ExprKind::Binary {
                op: BinaryOp::Pow,
                left: Box::new(expr),
                right: Box::new(right),
            },
        ))
    }

    fn parse_postfix_no_macro(&mut self) -> Result<Expr, ParseError> {
        self.parse_postfix_inner(false)
    }

    fn parse_postfix(&mut self) -> Result<Expr, ParseError> {
        self.parse_postfix_inner(true)
    }

    fn parse_member_name(&mut self) -> Result<String, ParseError> {
        if self.check(TokenKind::Identifier) {
            return Ok(self.advance().value);
        }
        let tok = self.current();
        // 允许部分关键字作成员名：`obj.match`、`std.sync.yield` 等。
        match tok.kind {
            TokenKind::KwMatch => {
                self.advance();
                Ok("match".into())
            }
            TokenKind::KwYield => {
                self.advance();
                Ok("yield".into())
            }
            TokenKind::KwDo => {
                self.advance();
                Ok("do".into())
            }
            _ => Err(ParseError::here(
                tok.line,
                tok.column,
                "expected field name",
            )),
        }
    }

    fn parse_postfix_inner(&mut self, allow_macro: bool) -> Result<Expr, ParseError> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.match_kind(TokenKind::LParen) {
                let args = self.parse_call_args(true)?;
                self.expect(TokenKind::RParen, "expected ')'")?;
                {
                    let __loc = expr.loc;
                    expr = Expr::new(
                        __loc,
                        ExprKind::Call {
                            callee: Box::new(expr),
                            args,
                        },
                    );
                }
            } else if allow_macro && (self.check(TokenKind::Hash) || self.check(TokenKind::LBrace))
            {
                let name = match &expr.kind {
                    ExprKind::Var(n) => n.clone(),
                    _ => {
                        if self.check(TokenKind::Hash) {
                            return Err(self.error(
                                "`#` 只能用于宏调用的原始界定符（name#{...}#），宏调用的目标必须是简单标识符",
                            ));
                        }
                        return Err(self.error("宏调用的目标必须是简单标识符"));
                    }
                };
                // 连续多个 `{...}` 组合为一次宏调用；组间以逗号连接，
                // 供宏体 `std.tokens.split_commas` 切分（如 `unless{x > 0} { body }`）。
                let mut tokens: Vec<Token> = Vec::new();
                let mut is_raw = false;
                let mut first = true;
                loop {
                    if self.check(TokenKind::Hash) {
                        // `#{n}{ ... }#{n}`：数连续 `#` 的个数 n，闭合需要
                        // `}` 后紧跟恰好 n 个 `#`；个数不一致报 E_RAW_DELIM_MISMATCH。
                        let n = self.count_hash_run();
                        self.expect(TokenKind::LBrace, "expected '{' after raw macro delimiter")?;
                        let group = self.collect_raw_macro_tokens(name.clone(), n)?;
                        if !first {
                            tokens.push(Token::new(TokenKind::Comma, ",", 0, 0));
                        }
                        tokens.extend(group);
                        is_raw = true;
                    } else if self.check(TokenKind::LBrace) {
                        self.advance(); // `{`
                        let group = self.collect_balanced_macro_tokens(name.clone())?;
                        if !first {
                            tokens.push(Token::new(TokenKind::Comma, ",", 0, 0));
                        }
                        tokens.extend(group);
                    } else {
                        break;
                    }
                    first = false;
                }
                {
                    let __loc = expr.loc;
                    expr = Expr::new(
                        __loc,
                        ExprKind::MacroCall {
                            name,
                            tokens,
                            is_raw,
                        },
                    );
                }
            } else if self.match_kind(TokenKind::Dot) {
                // `Type.(value)` 类型转换；否则为成员访问。
                if self.check(TokenKind::LParen) {
                    self.advance();
                    let value = if self.check(TokenKind::RParen) {
                        Expr::at(self.current().line, self.current().column, ExprKind::None)
                    } else {
                        self.parse_expr()?
                    };
                    self.expect(TokenKind::RParen, "expected ')'")?;
                    {
                        let __loc = expr.loc;
                        expr = Expr::new(
                            __loc,
                            ExprKind::TypeConvert {
                                type_expr: Box::new(expr),
                                value: Box::new(value),
                            },
                        );
                    }
                } else {
                    let field = self.parse_member_name()?;
                    {
                        let __loc = expr.loc;
                        expr = Expr::new(
                            __loc,
                            ExprKind::Member {
                                object: Box::new(expr),
                                field,
                            },
                        );
                    }
                }
            } else if self.check(TokenKind::LBracket) {
                self.match_kind(TokenKind::LBracket);
                if self.check(TokenKind::Colon) {
                    self.expect(TokenKind::Colon, "expected ':' in slice")?;
                    let end = if self.check(TokenKind::Colon) || self.check(TokenKind::RBracket) {
                        None
                    } else {
                        Some(Box::new(self.parse_expr()?))
                    };
                    let step = if self.match_kind(TokenKind::Colon) {
                        if self.check(TokenKind::RBracket) {
                            None
                        } else {
                            Some(Box::new(self.parse_expr()?))
                        }
                    } else {
                        None
                    };
                    self.expect(TokenKind::RBracket, "expected ']'")?;
                    {
                        let __loc = expr.loc;
                        expr = Expr::new(
                            __loc,
                            ExprKind::Slice {
                                object: Box::new(expr),
                                start: None,
                                end,
                                step,
                            },
                        );
                    }
                } else {
                    let first = self.parse_expr()?;
                    if self.match_kind(TokenKind::Colon) {
                        let end = if self.check(TokenKind::Colon) || self.check(TokenKind::RBracket)
                        {
                            None
                        } else {
                            Some(Box::new(self.parse_expr()?))
                        };
                        let step = if self.match_kind(TokenKind::Colon) {
                            if self.check(TokenKind::RBracket) {
                                None
                            } else {
                                Some(Box::new(self.parse_expr()?))
                            }
                        } else {
                            None
                        };
                        self.expect(TokenKind::RBracket, "expected ']'")?;
                        {
                            let __loc = expr.loc;
                            expr = Expr::new(
                                __loc,
                                ExprKind::Slice {
                                    object: Box::new(expr),
                                    start: Some(Box::new(first)),
                                    end,
                                    step,
                                },
                            );
                        }
                    } else {
                        // `a[i]`；多实参 `dict[text, num]` / `Union[num, text]` 收成 List 下标。
                        let index = if self.check(TokenKind::Comma) {
                            let mut items = vec![first];
                            while self.match_kind(TokenKind::Comma) {
                                if self.check(TokenKind::RBracket) {
                                    break;
                                }
                                items.push(self.parse_expr()?);
                            }
                            let loc = items[0].loc;
                            Expr::new(loc, ExprKind::List(items))
                        } else {
                            first
                        };
                        self.expect(TokenKind::RBracket, "expected ']'")?;
                        {
                            let __loc = expr.loc;
                            expr = Expr::new(
                                __loc,
                                ExprKind::Index {
                                    object: Box::new(expr),
                                    index: Box::new(index),
                                },
                            );
                        }
                    }
                }
            } else if self.match_kind(TokenKind::Question) {
                let loc = expr.loc;
                expr = Expr::new(
                    loc,
                    ExprKind::TryPropagate {
                        operand: Box::new(expr),
                    },
                );
            } else {
                break;
            }
        }
        Ok(expr)
    }

    /// `name{ ... }`：平衡收集到匹配的 `}`；内部 `()`/`[]`/`{}` 配平。
    /// 不配平是 `E_UNBALANCED_MACRO_ARGS`。
    fn collect_balanced_macro_tokens(&mut self, name: String) -> Result<Vec<Token>, ParseError> {
        let mut out = Vec::new();
        let mut depth: usize = 0;
        loop {
            let kind = self.current().kind;
            if kind == TokenKind::End {
                return Err(self.error(&format!("宏 {name} 的实参括号不配平")));
            }
            match kind {
                TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
                TokenKind::RParen | TokenKind::RBracket => {
                    // 不平衡的收括号：视为内容的一部分继续收集？规格要求配平，
                    // 但 `}` 是唯一终止符；`)`/`]` 未配平同样报错。
                    if depth == 0 {
                        return Err(self.error(&format!("宏 {name} 的实参括号不配平")));
                    }
                    depth -= 1;
                }
                TokenKind::RBrace => {
                    if depth == 0 {
                        self.advance(); // 消费终止 `}`
                        return Ok(out);
                    }
                    depth -= 1;
                }
                _ => {}
            }
            out.push(self.advance().clone());
        }
    }

    /// 数当前连续 `#`（Hash）token 的个数并全部消费。
    fn count_hash_run(&mut self) -> usize {
        let mut n = 0;
        while self.check(TokenKind::Hash) {
            self.advance();
            n += 1;
        }
        n
    }

    /// `name#{n}{ ... }#{n}`：不做括号配平，收到 `}` 后紧跟恰好 n 个 `#` 为止；
    /// `#` 个数不一致是 `E_RAW_DELIM_MISMATCH`。
    fn collect_raw_macro_tokens(
        &mut self,
        name: String,
        n: usize,
    ) -> Result<Vec<Token>, ParseError> {
        let mut out = Vec::new();
        loop {
            if self.current().kind == TokenKind::End {
                return Err(self.error(&format!("宏 {name} 的原始界定符 # 个数不匹配")));
            }
            if self.current().kind == TokenKind::RBrace {
                // 数 `}` 之后的连续 `#`；必须恰好等于 n（多算到非 Hash 为止）。
                let mut close_count = 0;
                while self.tokens.get(self.pos + 1 + close_count).map(|t| t.kind)
                    == Some(TokenKind::Hash)
                {
                    close_count += 1;
                }
                if close_count == n && n > 0 {
                    self.advance(); // `}`
                    for _ in 0..n {
                        self.advance(); // `#` × n
                    }
                    return Ok(out);
                }
            }
            out.push(self.advance().clone());
        }
    }

    fn parse_call_args(&mut self, allow_named: bool) -> Result<Vec<CallArg>, ParseError> {
        self.skip_newlines();
        if self.check(TokenKind::RParen) || self.check(TokenKind::RBrace) {
            return Ok(Vec::new());
        }
        let mut args = vec![self.parse_call_arg(allow_named)?];
        while self.match_kind(TokenKind::Comma) {
            self.skip_newlines();
            if self.check(TokenKind::RParen) || self.check(TokenKind::RBrace) {
                break;
            }
            args.push(self.parse_call_arg(allow_named)?);
        }
        Ok(args)
    }

    fn parse_call_arg(&mut self, allow_named: bool) -> Result<CallArg, ParseError> {
        if self.match_kind(TokenKind::StarStar) {
            return Ok(CallArg {
                name: None,
                is_splat: false,
                is_kwsplat: true,
                value: self.parse_expr()?,
            });
        }
        let is_splat = self.match_kind(TokenKind::Star);
        if allow_named && !is_splat && self.check(TokenKind::Identifier) {
            let name = self.current().value.clone();
            let next_is_assign =
                self.tokens.get(self.pos + 1).map(|t| t.kind) == Some(TokenKind::Assign);
            if next_is_assign {
                self.advance();
                self.expect(TokenKind::Assign, "expected '='")?;
                return Ok(CallArg {
                    name: Some(name),
                    is_splat: false,
                    is_kwsplat: false,
                    value: self.parse_expr()?,
                });
            }
        }
        Ok(CallArg {
            name: None,
            is_splat,
            is_kwsplat: false,
            value: self.parse_expr()?,
        })
    }

    fn parse_primary(&mut self) -> Result<Expr, ParseError> {
        match self.current().kind {
            TokenKind::KwIf => {
                let loc = self.loc_here();
                self.advance();
                let cond = self.parse_or()?;
                self.expect(
                    TokenKind::KwThen,
                    "expected 'then' in if-then-else expression",
                )?;
                let then_expr = self.parse_expr()?;
                self.expect(
                    TokenKind::KwElse,
                    "expected 'else' in if-then-else expression",
                )?;
                let else_expr = self.parse_expr()?;
                Ok(Expr::new(
                    loc,
                    ExprKind::IfThenElse {
                        cond: Box::new(cond),
                        then_expr: Box::new(then_expr),
                        else_expr: Box::new(else_expr),
                    },
                ))
            }
            TokenKind::NumLiteral => {
                let loc = self.loc_here();
                let v = self.advance().value;
                Ok(Expr::new(loc, ExprKind::Number(v)))
            }
            TokenKind::StringLiteral => {
                let loc = self.loc_here();
                let v = self.advance().value;
                Ok(Expr::new(loc, ExprKind::String(v)))
            }
            TokenKind::FStringLiteral => {
                let loc = self.loc_here();
                let tok = self.advance();
                Self::parse_fstring(loc, &tok.value, tok.fstring_interp_locs)
            }
            TokenKind::BytesLiteral => {
                let loc = self.loc_here();
                let v = self.advance().value;
                // 词法把每个字节编成 Latin-1 码点；`c as u8` 会截断非 Latin-1。
                let bytes: Vec<u8> = v
                    .chars()
                    .map(|c| {
                        u8::try_from(u32::from(c)).map_err(|_| {
                            ParseError::here(
                                loc.line,
                                loc.column,
                                "internal: bytes literal is not Latin-1",
                            )
                        })
                    })
                    .collect::<Result<Vec<u8>, ParseError>>()?;
                Ok(Expr::new(loc, ExprKind::Bytes(bytes)))
            }
            TokenKind::Identifier => {
                let loc = self.loc_here();
                let v = self.advance().value;
                match v.as_str() {
                    "true" => Ok(Expr::new(loc, ExprKind::Bool(true))),
                    "false" => Ok(Expr::new(loc, ExprKind::Bool(false))),
                    "none" => Ok(Expr::new(loc, ExprKind::None)),
                    // `quote_token`：非保留字，但后随 `(`/`with`/`{` 时按 quote_token 表达式处理。
                    "quote_token"
                        if matches!(
                            self.current().kind,
                            TokenKind::LParen | TokenKind::KwWith | TokenKind::LBrace
                        ) =>
                    {
                        self.pos -= 1;
                        self.parse_quote_expr()
                    }
                    _ => Ok(Expr::new(loc, ExprKind::Var(v))),
                }
            }
            TokenKind::Placeholder => {
                if !self.allow_placeholder {
                    return Err(self.error("'_' only valid in pipeline step or return wrapper"));
                }
                let loc = self.loc_here();
                self.advance();
                Ok(Expr::new(loc, ExprKind::Placeholder))
            }
            TokenKind::KwDo => {
                let loc = self.loc_here();
                self.advance();
                self.parse_do_func_expr(loc)
            }
            TokenKind::KwQuote => self.parse_quote_expr(),
            TokenKind::KwMatch => self.parse_match_expr(),
            TokenKind::KwSelect => self.parse_select_expr(),
            TokenKind::LParen => {
                let loc = self.loc_here();
                self.paren_depth += 1;
                self.advance();
                self.skip_newlines();
                if self.check(TokenKind::RParen) {
                    self.advance();
                    self.paren_depth -= 1;
                    return Ok(Expr::new(loc, ExprKind::Tuple(Vec::new())));
                }
                let first = self.parse_expr()?;
                self.skip_newlines();
                if self.match_kind(TokenKind::KwFor) {
                    let (items, guards) = self.parse_comp_clauses()?;
                    self.skip_newlines();
                    self.expect(TokenKind::RParen, "expected ')' after generator expression")?;
                    self.paren_depth -= 1;
                    return Ok(Expr::new(
                        loc,
                        ExprKind::GeneratorExp {
                            elem: Box::new(first),
                            items,
                            guards,
                        },
                    ));
                }
                if self.match_kind(TokenKind::Comma) {
                    let mut elems = vec![first];
                    self.skip_newlines();
                    if !self.check(TokenKind::RParen) {
                        loop {
                            elems.push(self.parse_expr()?);
                            self.skip_newlines();
                            if !self.match_kind(TokenKind::Comma) {
                                break;
                            }
                            self.skip_newlines();
                            if self.check(TokenKind::RParen) {
                                break;
                            }
                        }
                    }
                    self.expect(TokenKind::RParen, "expected ')'")?;
                    self.paren_depth -= 1;
                    return Ok(Expr::new(loc, ExprKind::Tuple(elems)));
                }
                self.expect(TokenKind::RParen, "expected ')'")?;
                self.paren_depth -= 1;
                Ok(first)
            }
            TokenKind::LBracket => {
                let loc = self.loc_here();
                self.bracket_depth += 1;
                self.advance();
                self.skip_newlines();
                if self.check(TokenKind::RBracket) {
                    self.advance();
                    self.bracket_depth -= 1;
                    return Ok(Expr::new(loc, ExprKind::List(Vec::new())));
                }
                let first = self.parse_expr()?;
                if self.match_kind(TokenKind::KwFor) {
                    let (items, guards) = self.parse_comp_clauses()?;
                    self.skip_newlines();
                    self.expect(TokenKind::RBracket, "expected ']'")?;
                    self.bracket_depth -= 1;
                    return Ok(Expr::new(
                        loc,
                        ExprKind::ListComp {
                            elem: Box::new(first),
                            items,
                            guards,
                        },
                    ));
                }
                let mut elems = vec![first];
                while self.match_kind(TokenKind::Comma) {
                    self.skip_newlines();
                    if self.check(TokenKind::RBracket) {
                        break;
                    }
                    elems.push(self.parse_expr()?);
                }
                self.skip_newlines();
                self.expect(TokenKind::RBracket, "expected ']'")?;
                self.bracket_depth -= 1;
                Ok(Expr::new(loc, ExprKind::List(elems)))
            }
            TokenKind::LBrace => {
                let loc = self.loc_here();
                self.brace_depth += 1;
                self.advance();
                self.skip_newlines();
                if self.check(TokenKind::RBrace) {
                    self.advance();
                    self.brace_depth -= 1;
                    // `{}` 为空字典；空集合字面量为 `{,}`（`set()` 仍可构造空集）。
                    return Ok(Expr::new(loc, ExprKind::Dict(Vec::new())));
                }
                if self.check(TokenKind::Comma) {
                    self.advance();
                    self.skip_newlines();
                    self.expect(TokenKind::RBrace, "expected '}' after '{,'")?;
                    self.brace_depth -= 1;
                    return Ok(Expr::new(loc, ExprKind::Set(Vec::new())));
                }
                let first = self.parse_expr()?;
                if self.match_kind(TokenKind::Colon) {
                    let value = self.parse_expr()?;
                    if self.match_kind(TokenKind::KwFor) {
                        let (items, guards) = self.parse_comp_clauses()?;
                        self.skip_newlines();
                        self.expect(TokenKind::RBrace, "expected '}'")?;
                        self.brace_depth -= 1;
                        return Ok(Expr::new(
                            loc,
                            ExprKind::DictComp {
                                key: Box::new(first),
                                value: Box::new(value),
                                items,
                                guards,
                            },
                        ));
                    }
                    let mut entries = vec![(first, value)];
                    while self.match_kind(TokenKind::Comma) {
                        self.skip_newlines();
                        if self.check(TokenKind::RBrace) {
                            break;
                        }
                        let k = self.parse_expr()?;
                        self.expect(TokenKind::Colon, "expected ':' in dict entry")?;
                        let v = self.parse_expr()?;
                        entries.push((k, v));
                    }
                    self.skip_newlines();
                    self.expect(TokenKind::RBrace, "expected '}'")?;
                    self.brace_depth -= 1;
                    Ok(Expr::new(loc, ExprKind::Dict(entries)))
                } else if self.match_kind(TokenKind::KwFor) {
                    let (items, guards) = self.parse_comp_clauses()?;
                    self.skip_newlines();
                    self.expect(TokenKind::RBrace, "expected '}'")?;
                    self.brace_depth -= 1;
                    Ok(Expr::new(
                        loc,
                        ExprKind::SetComp {
                            elem: Box::new(first),
                            items,
                            guards,
                        },
                    ))
                } else {
                    let mut elems = vec![first];
                    while self.match_kind(TokenKind::Comma) {
                        self.skip_newlines();
                        if self.check(TokenKind::RBrace) {
                            break;
                        }
                        elems.push(self.parse_expr()?);
                    }
                    self.skip_newlines();
                    self.expect(TokenKind::RBrace, "expected '}'")?;
                    self.brace_depth -= 1;
                    Ok(Expr::new(loc, ExprKind::Set(elems)))
                }
            }
            _ => Err(
                self.error(&crate::custom::render(&crate::custom::Diag::Parse(
                    crate::custom::ParseMsg::ExpectedExpression,
                ))),
            ),
        }
    }

    /// `for (x in xs, ...) if (cond) ...` — 推导式共用尾部。
    fn parse_comp_clauses(&mut self) -> Result<(Vec<ForItem>, Vec<Expr>), ParseError> {
        let items = self.parse_for_items_in_parens()?;
        let mut guards = Vec::new();
        while self.match_kind(TokenKind::KwIf) {
            self.expect(TokenKind::LParen, "expected '(' after if")?;
            guards.push(self.parse_expr()?);
            self.expect(TokenKind::RParen, "expected ')' after guard")?;
        }
        Ok((items, guards))
    }

    fn parse_match_expr(&mut self) -> Result<Expr, ParseError> {
        let loc = self.loc_here();
        self.advance();
        self.expect(TokenKind::LParen, "expected '(' after match")?;
        let subject = self.parse_expr()?;
        self.expect(TokenKind::RParen, "expected ')' after match subject")?;
        self.expect(TokenKind::LBrace, "expected '{' after match")?;
        let mut cases = Vec::new();
        self.skip_newlines();
        let mut else_block = None;
        while !self.check(TokenKind::RBrace) && !self.is_at_end() {
            if self.match_kind(TokenKind::KwCase) {
                let pattern = self.parse_pattern()?;
                let body = self.parse_block()?;
                cases.push(MatchCase { pattern, body });
                self.skip_newlines();
            } else if self.match_kind(TokenKind::KwElse) {
                else_block = Some(self.parse_block()?);
                self.skip_newlines();
            } else {
                return Err(self.error("expected 'case' or 'else' in match"));
            }
        }
        self.expect(TokenKind::RBrace, "expected '}' after match cases")?;
        if else_block.is_none() && self.match_kind(TokenKind::KwElse) {
            else_block = Some(self.parse_block()?);
        }
        Ok(Expr::new(
            loc,
            ExprKind::Match {
                subject: Box::new(subject),
                cases,
                else_block,
            },
        ))
    }

    fn parse_select_expr(&mut self) -> Result<Expr, ParseError> {
        let loc = self.loc_here();
        self.advance(); // select
        self.expect(TokenKind::LBrace, "expected '{' after select")?;
        let mut cases = Vec::new();
        self.skip_newlines();
        let mut else_block = None;
        while !self.check(TokenKind::RBrace) && !self.is_at_end() {
            if self.match_kind(TokenKind::KwCase) {
                let event = self.parse_expr()?;
                self.skip_newlines();
                let bind = if self.match_kind(TokenKind::KwAs) {
                    // `_` 是 Placeholder token，不是 Identifier；codegen 对 `_` 丢弃绑定值。
                    if self.match_kind(TokenKind::Placeholder) {
                        Some("_".into())
                    } else {
                        let name = self
                            .expect(TokenKind::Identifier, "expected name after 'as'")?
                            .value;
                        Some(name)
                    }
                } else {
                    None
                };
                let body = self.parse_block()?;
                cases.push(SelectCase { event, bind, body });
                self.skip_newlines();
            } else if self.match_kind(TokenKind::KwElse) {
                else_block = Some(self.parse_block()?);
                self.skip_newlines();
            } else {
                return Err(self.error("expected 'case' or 'else' in select"));
            }
        }
        self.expect(TokenKind::RBrace, "expected '}' after select cases")?;
        if else_block.is_none() && self.match_kind(TokenKind::KwElse) {
            else_block = Some(self.parse_block()?);
        }
        Ok(Expr::new(loc, ExprKind::Select { cases, else_block }))
    }
}

fn expr_to_pattern(expr: Expr) -> Result<Pattern, ParseError> {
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

fn expr_to_lvalue(expr: Expr) -> Result<LValue, ParseError> {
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
