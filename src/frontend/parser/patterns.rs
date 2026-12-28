//! 解构与 match 模式解析。

use super::*;

impl Parser {
    /// `(a, [b, *rest], _)` / `[x, y]` / `name` / `_`
    pub(super) fn parse_destruct_pattern(&mut self) -> Result<DestructPattern, ParseError> {
        self.with_expr_depth(Self::parse_destruct_pattern_inner)
    }

    fn parse_destruct_pattern_inner(&mut self) -> Result<DestructPattern, ParseError> {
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

    pub(super) fn parse_pattern(&mut self) -> Result<Pattern, ParseError> {
        self.with_expr_depth(Self::parse_pattern_inner)
    }

    fn parse_pattern_inner(&mut self) -> Result<Pattern, ParseError> {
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
}
