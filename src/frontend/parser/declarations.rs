//! 顶层声明：类型、函数/协议/结构/枚举/变体、宏与导入。

use super::*;

impl Parser {
    /// `: T` / `:: T` — 注解是普通表达式（`num`、`list[num]`、`type(do(){})`、`C.types.int`…）。
    pub(super) fn parse_optional_type(&mut self) -> Result<(Option<Expr>, bool), ParseError> {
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

    pub(super) fn parse_decorator_prefix(&mut self) -> Result<Vec<Expr>, ParseError> {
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
        matches!(self.current().kind, TokenKind::KwFunc | TokenKind::KwDo)
            || (self.current().kind == TokenKind::KwWith
                && self.tokens.get(self.pos + 1).map(|t| t.kind) == Some(TokenKind::KwMake))
    }

    pub(super) fn apply_decorators_to_expr(decorators: Vec<Expr>, inner: Expr) -> Expr {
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

    pub(super) fn parse_func_decl(
        &mut self,
        visibility: Visibility,
        decorators: Vec<Expr>,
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
        let is_generator = crate::ast::block_has_yield(&body);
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

    pub(super) fn parse_protocol_decl(
        &mut self,
        visibility: Visibility,
    ) -> Result<Stmt, ParseError> {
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
    pub(super) fn parse_macro_decl(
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

    pub(super) fn parse_friend_func_decl(
        &mut self,
        visibility: Visibility,
    ) -> Result<Stmt, ParseError> {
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
    pub(super) fn parse_quote_expr(&mut self) -> Result<Expr, ParseError> {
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

    pub(super) fn parse_optional_return(
        &mut self,
    ) -> Result<(Option<Expr>, bool, Option<Expr>), ParseError> {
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

    pub(super) fn parse_param_list(&mut self) -> Result<Vec<FuncParam>, ParseError> {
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

    pub(super) fn parse_enum(&mut self, visibility: Visibility) -> Result<Stmt, ParseError> {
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
                let is_generator = crate::ast::block_has_yield(&body);
                methods.push(EnumMethodDecl {
                    name: mname,
                    params,
                    body,
                    is_generator,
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

    pub(super) fn parse_variant(&mut self, visibility: Visibility) -> Result<Stmt, ParseError> {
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

    pub(super) fn parse_struct(
        &mut self,
        visibility: Visibility,
        typed: bool,
    ) -> Result<Stmt, ParseError> {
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
                let is_generator = crate::ast::block_has_yield(&body);
                methods.push(StructMethod {
                    name: mname,
                    params,
                    outside,
                    overload,
                    return_type,
                    return_strong,
                    return_wrapper,
                    body,
                    is_generator,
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

    pub(super) fn parse_import(&mut self) -> Result<Stmt, ParseError> {
        if self.check(TokenKind::StringLiteral) {
            let tok = self.advance();
            let mut attrs = Vec::new();
            while self.check(TokenKind::Dot) {
                if self.tokens.get(self.pos + 1).map(|t| t.kind) == Some(TokenKind::LBrace) {
                    self.advance();
                    return self.parse_import_items(ModuleRef::FilePath {
                        path: tok.value,
                        attrs,
                    });
                }
                self.advance();
                attrs.push(self.parse_member_name()?);
            }
            if !attrs.is_empty() {
                return Err(self.error("expected '{' after import member path"));
            }
            let alias = if self.match_kind(TokenKind::KwAs) {
                Some(
                    self.expect(TokenKind::Identifier, "expected alias after 'as'")?
                        .value,
                )
            } else {
                None
            };
            return Ok(Stmt::Import {
                path: tok.value,
                path_is_string: true,
                alias,
            });
        }
        let mut parts = vec![
            self.expect(TokenKind::Identifier, "expected module path")?
                .value,
        ];
        while self.check(TokenKind::Dot) {
            if self.tokens.get(self.pos + 1).map(|t| t.kind) == Some(TokenKind::LBrace) {
                self.advance();
                return self.parse_import_items(ModuleRef::Qualified(parts));
            }
            self.advance();
            parts.push(
                self.expect(TokenKind::Identifier, "expected identifier in module path")?
                    .value,
            );
        }
        let alias = if self.match_kind(TokenKind::KwAs) {
            Some(
                self.expect(TokenKind::Identifier, "expected alias after 'as'")?
                    .value,
            )
        } else {
            None
        };
        Ok(Stmt::Import {
            path: parts.join("."),
            path_is_string: false,
            alias,
        })
    }

    fn parse_import_items(&mut self, module: ModuleRef) -> Result<Stmt, ParseError> {
        self.expect(TokenKind::LBrace, "expected '{' after module path")?;
        let items = self.parse_use_list()?;
        self.expect(TokenKind::RBrace, "expected '}' in import statement")?;
        Ok(Stmt::Use { module, items })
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
}
