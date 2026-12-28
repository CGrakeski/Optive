//! 表达式优先级、postfix/primary、调用参数、f-string 与宏 token。

use super::*;

impl Parser {
    pub(super) fn parse_do_func_expr(&mut self, loc: SourceLoc) -> Result<Expr, ParseError> {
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
                let end = crate::frontend::string_literals::interpolation_end(raw, start).map_err(
                    |message| ParseError::Message {
                        line: open.0,
                        column: open.1,
                        message,
                    },
                )?;
                let inner = &raw[start..end];
                if let Some((expr_src, spec_src)) =
                    crate::frontend::string_literals::split_format_spec(inner)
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

    pub(super) fn is_expr_start(&self) -> bool {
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
                | TokenKind::KwGo
                | TokenKind::KwAwait
                | TokenKind::KwIf
                | TokenKind::Placeholder
        )
    }

    pub(super) fn parse_expr(&mut self) -> Result<Expr, ParseError> {
        self.with_expr_depth(Self::parse_named_assign)
    }

    /// 海象赋值：`name := expr`（右结合于本层；优先级低于三元 / 管道）。
    fn parse_named_assign(&mut self) -> Result<Expr, ParseError> {
        if self.check(TokenKind::Identifier)
            && self.tokens.get(self.pos + 1).map(|t| t.kind) == Some(TokenKind::ColonEq)
        {
            let loc = self.loc_here();
            let name = self.advance().value;
            self.advance(); // :=
            let value = self.with_expr_depth(Self::parse_named_assign)?;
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
                let then_expr = self.with_expr_depth(Self::parse_ternary)?;
                self.expect(
                    TokenKind::KwElse,
                    "expected 'else' in if-then-else expression",
                )?;
                let else_expr = self.with_expr_depth(Self::parse_ternary)?;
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
        let mut chain = 0usize;
        while self.match_kind(TokenKind::Pipe) {
            chain += 1;
            self.check_parse_chain(chain)?;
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
                    operand: Box::new(self.with_expr_depth(Self::parse_not)?),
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
        let mut chain = 0usize;
        while self.match_kind(token) {
            chain += 1;
            self.check_parse_chain(chain)?;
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

    pub(super) fn parse_is_ex(&mut self, allow_macro: bool) -> Result<Expr, ParseError> {
        let mut expr = self.parse_comparison_ex(allow_macro)?;
        let mut chain = 0usize;
        while self.match_kind(TokenKind::KwIs) {
            chain += 1;
            self.check_parse_chain(chain)?;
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
        let mut chain = 0usize;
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
            chain += 1;
            self.check_parse_chain(chain)?;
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
        let mut chain = 0usize;
        loop {
            self.skip_newlines();
            if !self.check(token) {
                break;
            }
            chain += 1;
            self.check_parse_chain(chain)?;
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
        let mut chain = 0usize;
        loop {
            self.skip_newlines();
            let op = match self.current().kind {
                TokenKind::LtLt => BinaryOp::LShift,
                TokenKind::GtGt => BinaryOp::RShift,
                _ => break,
            };
            chain += 1;
            self.check_parse_chain(chain)?;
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
        let mut chain = 0usize;
        loop {
            self.skip_newlines();
            let op = match self.current().kind {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            chain += 1;
            self.check_parse_chain(chain)?;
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
        let mut chain = 0usize;
        loop {
            self.skip_newlines();
            let op = match self.current().kind {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                TokenKind::Percent => BinaryOp::Mod,
                _ => break,
            };
            chain += 1;
            self.check_parse_chain(chain)?;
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
                    operand: Box::new(
                        self.with_expr_depth(|parser| parser.parse_unary_ex(allow_macro))?,
                    ),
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
                    operand: Box::new(
                        self.with_expr_depth(|parser| parser.parse_unary_ex(allow_macro))?,
                    ),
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
                    operand: Box::new(
                        self.with_expr_depth(|parser| parser.parse_unary_ex(allow_macro))?,
                    ),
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
        let right = self.with_expr_depth(|parser| parser.parse_unary_ex(allow_macro))?;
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

    pub(super) fn parse_postfix_no_macro(&mut self) -> Result<Expr, ParseError> {
        self.parse_postfix_inner(false)
    }

    pub(super) fn parse_postfix(&mut self) -> Result<Expr, ParseError> {
        self.parse_postfix_inner(true)
    }

    pub(super) fn parse_member_name(&mut self) -> Result<String, ParseError> {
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
        let mut chain = 0usize;
        loop {
            chain += 1;
            self.check_parse_chain(chain)?;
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
