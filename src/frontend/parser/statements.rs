//! 语句分派与 with/block/if/for/par/try/match。

use super::*;

impl Parser {
    pub(super) fn parse_stmt_after_modifiers(
        &mut self,
        vis: Visibility,
        is_const: bool,
    ) -> Result<Stmt, ParseError> {
        // 语句位置也可以写块；`...` 在此同样是空块（故 `{...}` 自然是 `{{}}`）。
        if vis == Visibility::Default && !is_const && self.match_kind(TokenKind::Ellipsis) {
            return Ok(Stmt::Block(Block::new()));
        }
        if vis == Visibility::Default
            && !is_const
            && self.check(TokenKind::Identifier)
            && self.current().value == "use"
            && let Some(next) = self.tokens.get(self.pos + 1)
            && next.line == self.current().line
            && matches!(next.kind, TokenKind::Identifier | TokenKind::StringLiteral)
        {
            return Err(self.error(
                "`use` import syntax was removed; write `import ...` instead (for example `import std.math.{ range }`)",
            ));
        }

        if self.check(TokenKind::KwWith)
            && self.tokens.get(self.pos + 1).map(|t| t.kind) == Some(TokenKind::LParen)
        {
            self.advance();
            return self.parse_with_stmt();
        }

        let mut decorators = self.parse_decorator_prefix()?;
        if self.match_kind(TokenKind::KwWith) {
            decorators.extend(self.parse_decorator_prefix()?);
            self.expect(TokenKind::KwMake, "expected 'make' after with")?;
            if self.match_kind(TokenKind::KwFunc) {
                return self.parse_func_decl(vis, decorators, false);
            }
            if self.check(TokenKind::KwDo) {
                let loc = self.loc_here();
                self.advance();
                let do_expr = self.parse_do_func_expr(loc)?;
                return Ok(Stmt::Expr(Self::apply_decorators_to_expr(
                    decorators, do_expr,
                )));
            }
            return Err(self.error("expected 'func' or 'do' after with make"));
        }
        if !is_const && self.match_kind(TokenKind::KwFunc) {
            return self.parse_func_decl(vis, decorators, false);
        }

        if is_const {
            if self.match_kind(TokenKind::KwMacro) {
                return self.parse_macro_decl(vis, true);
            }
            if self.match_kind(TokenKind::KwFunc) {
                return self.parse_func_decl(vis, decorators, true);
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
            if let Ok(pattern) = self.parse_destruct_pattern()
                && self.match_kind(TokenKind::Assign)
            {
                let value = self.parse_expr()?;
                return Ok(Stmt::DestructAssign { pattern, value });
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
            if let Ok(pattern) = self.parse_destruct_pattern()
                && self.match_kind(TokenKind::Assign)
            {
                let value = self.parse_expr()?;
                return Ok(Stmt::DestructAssign { pattern, value });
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

    pub(super) fn parse_visibility(&mut self) -> Visibility {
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

    pub(super) fn parse_block(&mut self) -> Result<Block, ParseError> {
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

    pub(super) fn parse_for_items_in_parens(&mut self) -> Result<Vec<ForItem>, ParseError> {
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
    pub(super) fn parse_par_block_exprs(&mut self) -> Result<Vec<Expr>, ParseError> {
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
                    ));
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
}
