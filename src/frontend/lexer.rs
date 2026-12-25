use crate::error::LexError;
use crate::token::{keyword_or_ident, Token, TokenKind};

enum StringEscape {
    Character(char),
    Byte(u8),
    Octal(u16),
    Unknown(char),
    Continuation,
}

impl StringEscape {
    fn append_text(self, out: &mut String, fstring: bool) {
        let ch = match self {
            Self::Character(ch) => ch,
            Self::Byte(byte) => char::from(byte),
            Self::Octal(value) => char::from_u32(u32::from(value)).unwrap_or('\u{fffd}'),
            Self::Unknown(ch) => {
                out.push('\\');
                ch
            }
            Self::Continuation => return,
        };
        // A brace produced by an escape is literal text, never interpolation.
        if fstring && matches!(ch, '{' | '}') {
            out.push(ch);
        }
        out.push(ch);
    }

    fn append_bytes(self, out: &mut Vec<u8>) -> Result<(), String> {
        match self {
            Self::Byte(byte) => out.push(byte),
            Self::Octal(value) => out.push(
                u8::try_from(value).map_err(|_| "octal escape in bytes literal exceeds 255")?,
            ),
            Self::Character(ch) => {
                let mut buffer = [0; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buffer).as_bytes());
            }
            Self::Unknown(ch) if ch.is_ascii() => {
                out.push(b'\\');
                out.push(ch as u8);
            }
            Self::Unknown(_) => return Err("non-ASCII escape in bytes literal".into()),
            Self::Continuation => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputStatus {
    Complete,
    Incomplete,
}

impl InputStatus {
    #[must_use]
    pub const fn is_incomplete(self) -> bool {
        matches!(self, Self::Incomplete)
    }
}

/// Classify whether more input can complete the current token/delimiter stream.
///
/// This deliberately does not validate syntax; it reuses the real lexer so
/// strings/comments/f-strings (including nested interpolations) are classified
/// exactly as they are tokenized.
#[must_use]
pub fn input_status(source: &str) -> InputStatus {
    let mut lexer = Lexer::new(source);
    lexer.skip_bom();
    let (mut paren, mut bracket, mut brace) = (0usize, 0usize, 0usize);
    loop {
        match lexer.next_spanned_token() {
            Ok(None) => break,
            Ok(Some((_, _, tok))) => match tok.kind {
                TokenKind::LParen => paren += 1,
                TokenKind::RParen => paren = paren.saturating_sub(1),
                TokenKind::LBracket => bracket += 1,
                TokenKind::RBracket => bracket = bracket.saturating_sub(1),
                TokenKind::LBrace => brace += 1,
                TokenKind::RBrace => brace = brace.saturating_sub(1),
                _ => {}
            },
            Err(LexError::Message { message, .. }) => {
                // EOF 处的“未闭合/未结束”构造还可能由后续输入补全；
                // 其它词法错误已经是确定的非法输入。
                if message.starts_with("unterminated") || message.starts_with("unclosed") {
                    return InputStatus::Incomplete;
                }
                break;
            }
        }
    }
    if paren > 0 || bracket > 0 || brace > 0 {
        InputStatus::Incomplete
    } else {
        InputStatus::Complete
    }
}

/// f-string 插值在源文件中的绝对位置（行、列）。
type InterpLoc = (usize, usize);
/// `read_fstring_body` 成功结果：解码后的内容与各插值的绝对位置。
type FStringBody = (String, Vec<InterpLoc>);
/// `read_fstring_body` 失败结果：错误消息与出错位置；未闭合本体用 `None`。
type FStringBodyError = (String, Option<InterpLoc>);

pub struct Lexer {
    source: String,
    pos: usize,
    line: usize,
    column: usize,
    last_kind: Option<TokenKind>,
    /// 块注释未闭合时置位，由 `tokenize` 报错。
    unclosed_block_comment: bool,
}

impl Lexer {
    pub fn new(source: impl Into<String>) -> Self {
        Self::new_at(source, 1, 1)
    }

    /// 从指定的绝对源码行列开始词法分析。用于独立解析的源码片段
    /// （如 f-string 插值体），使产出的 token 与 AST 节点 `loc` 从源头
    /// 就是绝对坐标，而不是片段内的相对坐标。
    #[must_use]
    pub fn new_at(source: impl Into<String>, line: usize, column: usize) -> Self {
        Self {
            source: source.into(),
            pos: 0,
            line,
            column,
            last_kind: None,
            unclosed_block_comment: false,
        }
    }

    pub fn tokenize(mut self) -> Result<Vec<Token>, LexError> {
        let mut tokens = Vec::new();
        self.skip_bom();
        while !self.is_at_end() {
            if self.skip_whitespace() {
                continue;
            }
            let start_line = self.line;
            let start_col = self.column;
            if let Some(tok) = self.lex_comment(start_line, start_col) {
                if self.unclosed_block_comment {
                    return Err(LexError::Message {
                        line: start_line,
                        column: start_col,
                        message: "unterminated block comment".into(),
                    });
                }
                tokens.push(tok);
                continue;
            }
            let tok = self.next_token();
            if tok.kind == TokenKind::Mismatch {
                let message = self.mismatch_message(&tok);
                // Mismatch token 自带的行列即出错位置：常规 mismatch 与
                // token 起点一致，f-string 插值错误则指向出错的 `{`。
                return Err(LexError::Message {
                    line: tok.line,
                    column: tok.column,
                    message,
                });
            }
            self.last_kind = Some(tok.kind);
            tokens.push(tok);
        }
        tokens.push(Token::new(TokenKind::End, "", self.line, self.column));
        Ok(tokens)
    }

    /// 读取下一个非空白 token 及其在当前源码中的字节区间。
    /// 注释作为 token 返回；词法错误与 `tokenize` 共用同一套诊断。
    pub(crate) fn next_spanned_token(&mut self) -> Result<Option<(usize, usize, Token)>, LexError> {
        loop {
            if self.is_at_end() {
                return Ok(None);
            }
            if self.skip_whitespace() {
                continue;
            }
            let start_line = self.line;
            let start_col = self.column;
            let start = self.pos;
            if let Some(tok) = self.lex_comment(start_line, start_col) {
                if self.unclosed_block_comment {
                    return Err(LexError::Message {
                        line: start_line,
                        column: start_col,
                        message: "unterminated block comment".into(),
                    });
                }
                return Ok(Some((start, self.pos, tok)));
            }
            let tok = self.next_token();
            if tok.kind == TokenKind::Mismatch {
                let message = self.mismatch_message(&tok);
                return Err(LexError::Message {
                    line: tok.line,
                    column: tok.column,
                    message,
                });
            }
            if tok.kind == TokenKind::End {
                return Ok(None);
            }
            self.last_kind = Some(tok.kind);
            return Ok(Some((start, self.pos, tok)));
        }
    }

    /// 边界扫描用：未知的单字符错误不终止扫描，让真正的表达式解析器在
    /// 绝对位置报告该错误；未闭合字面量/注释仍返回错误。
    pub(crate) fn next_spanned_token_lenient(
        &mut self,
    ) -> Result<Option<(usize, usize, Token)>, LexError> {
        loop {
            if self.is_at_end() {
                return Ok(None);
            }
            if self.skip_whitespace() {
                continue;
            }
            let start_line = self.line;
            let start_col = self.column;
            let start = self.pos;
            if let Some(tok) = self.lex_comment(start_line, start_col) {
                if self.unclosed_block_comment {
                    return Err(LexError::Message {
                        line: start_line,
                        column: start_col,
                        message: "unterminated block comment".into(),
                    });
                }
                return Ok(Some((start, self.pos, tok)));
            }
            let tok = self.next_token();
            if tok.kind == TokenKind::Mismatch {
                let message = self.mismatch_message(&tok);
                let recoverable = !tok.value.starts_with("unterminated")
                    && !tok.value.starts_with("non-ASCII")
                    && !tok.value.contains(' ');
                if !recoverable {
                    return Err(LexError::Message {
                        line: tok.line,
                        column: tok.column,
                        message,
                    });
                }
                if self.pos == start {
                    self.consume_char();
                }
                return Ok(Some((start, self.pos, tok)));
            }
            if tok.kind == TokenKind::End {
                return Ok(None);
            }
            self.last_kind = Some(tok.kind);
            return Ok(Some((start, self.pos, tok)));
        }
    }

    fn mismatch_message(&self, tok: &Token) -> String {
        if tok.value.starts_with("unterminated")
            || tok.value.starts_with("non-ASCII")
            || tok.value.contains(' ')
        {
            tok.value.clone()
        } else if tok.value.is_empty() {
            format!("unexpected character {:?}", self.peek_char())
        } else {
            format!(
                "unexpected character {:?}",
                tok.value.chars().next().unwrap_or('?')
            )
        }
    }

    /// REPL / 高亮用：尽力产出 `(byte_start, byte_end, kind)`，遇错截断且不失败。
    /// 空白不产出 span（由调用方按间隙原样拷贝）。
    #[must_use]
    pub fn tokenize_spans(mut self) -> Vec<(usize, usize, TokenKind)> {
        let mut spans = Vec::new();
        self.skip_bom();
        while !self.is_at_end() {
            if self.skip_whitespace() {
                continue;
            }
            let start_line = self.line;
            let start_col = self.column;
            let start = self.pos;
            if let Some(tok) = self.lex_comment(start_line, start_col) {
                spans.push((start, self.pos, tok.kind));
                if self.unclosed_block_comment {
                    break;
                }
                continue;
            }
            let tok = self.next_token();
            let end = self.pos;
            if tok.kind == TokenKind::End {
                break;
            }
            if tok.kind == TokenKind::Mismatch {
                let kind = if tok.value.starts_with("unterminated") {
                    // 未闭合字面量：按字面量色扫到行末，便于边敲边看。
                    TokenKind::StringLiteral
                } else {
                    TokenKind::Mismatch
                };
                let end = if end > start { end } else { self.source.len() };
                spans.push((start, end, kind));
                if end < self.source.len() {
                    spans.push((end, self.source.len(), TokenKind::Mismatch));
                }
                break;
            }
            spans.push((start, end, tok.kind));
            self.last_kind = Some(tok.kind);
        }
        spans
    }

    fn skip_bom(&mut self) {
        if self.source.starts_with('\u{feff}') {
            self.pos += '\u{feff}'.len_utf8();
        }
    }

    const fn is_at_end(&self) -> bool {
        self.pos >= self.source.len()
    }

    fn peek_char(&self) -> Option<char> {
        self.source[self.pos..].chars().next()
    }

    fn consume_char(&mut self) -> Option<char> {
        let ch = self.peek_char()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(ch)
    }

    fn skip_whitespace(&mut self) -> bool {
        let mut skipped = false;
        while matches!(self.peek_char(), Some(' ' | '\t' | '\r')) {
            self.consume_char();
            skipped = true;
        }
        skipped
    }

    fn lex_comment(&mut self, line: usize, column: usize) -> Option<Token> {
        if self.source[self.pos..].starts_with("//") {
            self.consume_char();
            self.consume_char();
            let mut text = String::new();
            while let Some(ch) = self.peek_char() {
                if ch == '\n' {
                    break;
                }
                text.push(ch);
                self.consume_char();
            }
            return Some(Token::new(TokenKind::LineComment, text, line, column));
        }
        if self.source[self.pos..].starts_with("/*") {
            self.consume_char(); // '/'
            self.consume_char(); // '*'
            let mut text = String::new();
            let mut closed = false;
            while !self.is_at_end() {
                if self.source[self.pos..].starts_with("*/") {
                    self.consume_char();
                    self.consume_char();
                    closed = true;
                    break;
                }
                if let Some(ch) = self.consume_char() {
                    text.push(ch);
                }
            }
            if !closed {
                self.unclosed_block_comment = true;
            }
            return Some(Token::new(TokenKind::BlockComment, text, line, column));
        }
        None
    }

    fn next_token(&mut self) -> Token {
        let line = self.line;
        let col = self.column;
        let ch = match self.peek_char() {
            Some(c) => c,
            None => return Token::new(TokenKind::End, "", line, col),
        };

        if ch == '\n' {
            self.consume_char();
            return Token::new(TokenKind::Newline, "\\n", line, col);
        }

        // `#`：宏原始界定符标记。每个 `#` 字符产一个独立的 Hash token，
        // 与 `{` / `}` 的配对完全由 parser 负责；lexer 对宏语法一无所知。
        if ch == '#' {
            self.consume_char();
            return Token::new(TokenKind::Hash, "#", line, col);
        }

        if self.source[self.pos..].starts_with("f\"\"\"") {
            return self.read_fstring_triple(line, col);
        }
        if self.source[self.pos..].starts_with("f\"") {
            return self.read_fstring(line, col);
        }

        if self.source[self.pos..].starts_with("b\"") {
            return self.read_bytes_string(line, col);
        }

        // 原始字符串：`r"..."` / `r"""..."""`（`r` 后必须是引号，否则走标识符）
        if ch == 'r' {
            let rest = &self.source[self.pos + 'r'.len_utf8()..];
            if rest.starts_with("\"\"\"") {
                return self.read_raw_triple(line, col);
            }
            if rest.starts_with('"') {
                return self.read_raw_string(line, col);
            }
        }

        if self.source[self.pos..].starts_with("\"\"\"") {
            return self.read_string_triple(line, col);
        }
        if ch == '"' {
            return self.read_string(line, col);
        }

        if ch == '_' && !self.identifier_continues_at(1) {
            self.consume_char();
            return Token::new(TokenKind::Placeholder, "_", line, col);
        }

        if ch.is_ascii_digit() {
            return self.read_number(line, col);
        }
        // `.1` 只在表达式起点合法；`a.1` / `(x).1` 的点是成员访问，不能收成小数。
        if ch == '.' && self.peek_next_is_digit() && !self.follows_complete_expr() {
            return self.read_number(line, col);
        }

        if ch == '-' && self.peek_next_is_number_start() && !self.follows_complete_expr() {
            return self.read_number(line, col);
        }

        if is_ident_start(ch) {
            return self.read_ident(line, col);
        }

        // 三点省略号：保留为 Ellipsis。仅在语法需要块的位置（如 `func f() ...`）
        // 由解析器当成空块 `{}`；`catch (e: ...)` 等处保持原义。
        if self.source[self.pos..].starts_with("...") {
            self.pos += 3;
            self.column += 3;
            return Token::new(TokenKind::Ellipsis, "...", line, col);
        }

        // 双字符运算符（`<<`/`>>` 须先于 `<`/`>`）
        let two = &self.source[self.pos..];
        let (kind, len, text) = if two.starts_with("==") {
            (TokenKind::EqEq, 2, "==")
        } else if two.starts_with("!=") {
            (TokenKind::Ne, 2, "!=")
        } else if two.starts_with("<=") {
            (TokenKind::Le, 2, "<=")
        } else if two.starts_with(">=") {
            (TokenKind::Ge, 2, ">=")
        } else if two.starts_with("<<") {
            (TokenKind::LtLt, 2, "<<")
        } else if two.starts_with(">>") {
            (TokenKind::GtGt, 2, ">>")
        } else if two.starts_with("->") {
            (TokenKind::Arrow, 2, "->")
        } else if two.starts_with("=>") {
            (TokenKind::FatArrow, 2, "=>")
        } else if two.starts_with("|>") {
            (TokenKind::Pipe, 2, "|>")
        } else if two.starts_with("**") {
            (TokenKind::StarStar, 2, "**")
        } else if two.starts_with("::") {
            (TokenKind::ColonColon, 2, "::")
        } else if two.starts_with(":=") {
            (TokenKind::ColonEq, 2, ":=")
        } else {
            (TokenKind::Mismatch, 0, "")
        };
        if len > 0 {
            self.pos += len;
            self.column += len;
            return Token::new(kind, text, line, col);
        }

        let kind = match ch {
            '+' => TokenKind::Plus,
            '-' => TokenKind::Minus,
            '*' => TokenKind::Star,
            '/' => TokenKind::Slash,
            '%' => TokenKind::Percent,
            '&' => TokenKind::Ampersand,
            '^' => TokenKind::Caret,
            '~' => TokenKind::Tilde,
            '!' => TokenKind::Bang,
            '?' => TokenKind::Question,
            '<' => TokenKind::Lt,
            '>' => TokenKind::Gt,
            '=' => TokenKind::Assign,
            ',' => TokenKind::Comma,
            '.' => TokenKind::Dot,
            ':' => TokenKind::Colon,
            '|' => TokenKind::Bar,
            '(' => TokenKind::LParen,
            ')' => TokenKind::RParen,
            '{' => TokenKind::LBrace,
            '}' => TokenKind::RBrace,
            '[' => TokenKind::LBracket,
            ']' => TokenKind::RBracket,
            _ => TokenKind::Mismatch,
        };
        if kind == TokenKind::Mismatch {
            return Token::new(kind, ch.to_string(), line, col);
        }
        self.consume_char();
        Token::new(kind, ch.to_string(), line, col)
    }

    fn peek_next_is_digit(&self) -> bool {
        let rest = self.source[self.pos + '.'.len_utf8()..].chars().next();
        rest.is_some_and(|c| c.is_ascii_digit())
    }

    /// 已完成的主表达式/后缀之后：`-` 是减法而非负数字面量；`.1` 是成员访问而非小数。
    const fn follows_complete_expr(&self) -> bool {
        matches!(
            self.last_kind,
            Some(
                TokenKind::Identifier
                    | TokenKind::NumLiteral
                    | TokenKind::StringLiteral
                    | TokenKind::FStringLiteral
                    | TokenKind::BytesLiteral
                    | TokenKind::RParen
                    | TokenKind::RBracket
                    | TokenKind::RBrace
                    | TokenKind::Placeholder
            )
        )
    }

    fn peek_next_is_number_start(&self) -> bool {
        let mut iter = self.source[self.pos + '-'.len_utf8()..].chars();
        match iter.next() {
            Some(c) if c.is_ascii_digit() => true,
            Some('.') => iter.next().is_some_and(|c| c.is_ascii_digit()),
            _ => false,
        }
    }

    fn read_string(&mut self, line: usize, col: usize) -> Token {
        self.consume_char(); // 起始引号
        match self.read_string_body(false, false) {
            Ok(out) => Token::new(TokenKind::StringLiteral, out, line, col),
            Err(msg) => Token::new(TokenKind::Mismatch, msg, line, col),
        }
    }

    /// 多行字符串 `"""..."""`（支持转义与换行）。
    fn read_string_triple(&mut self, line: usize, col: usize) -> Token {
        self.pos += 3;
        self.column += 3;
        match self.read_string_body(true, false) {
            Ok(out) => Token::new(TokenKind::StringLiteral, out, line, col),
            Err(msg) => Token::new(TokenKind::Mismatch, msg, line, col),
        }
    }

    /// 原始字符串 `r"..."`（不处理转义；不可跨行）。
    fn read_raw_string(&mut self, line: usize, col: usize) -> Token {
        self.pos += 'r'.len_utf8();
        self.column += 1;
        self.consume_char(); // 起始引号
        match self.read_string_body(false, true) {
            Ok(out) => Token::new(TokenKind::StringLiteral, out, line, col),
            Err(msg) => Token::new(TokenKind::Mismatch, msg, line, col),
        }
    }

    /// 原始多行字符串 `r"""..."""`。
    fn read_raw_triple(&mut self, line: usize, col: usize) -> Token {
        self.pos += 'r'.len_utf8();
        self.column += 1;
        self.pos += 3;
        self.column += 3;
        match self.read_string_body(true, true) {
            Ok(out) => Token::new(TokenKind::StringLiteral, out, line, col),
            Err(msg) => Token::new(TokenKind::Mismatch, msg, line, col),
        }
    }

    /// `triple`：以 `"""` 结束并可含换行；`raw`：反斜杠原样保留。
    fn read_string_body(&mut self, triple: bool, raw: bool) -> Result<String, String> {
        let mut out = String::new();
        while let Some(ch) = self.peek_char() {
            if triple {
                if self.source[self.pos..].starts_with("\"\"\"") {
                    self.pos += 3;
                    self.column += 3;
                    return Ok(out);
                }
            } else if ch == '"' {
                self.consume_char();
                return Ok(out);
            } else if ch == '\n' {
                return Err("unterminated string".into());
            }
            if !raw && ch == '\\' {
                self.consume_char();
                self.read_string_escape()?.append_text(&mut out, false);
                continue;
            }
            out.push(ch);
            self.consume_char();
        }
        Err(if triple {
            "unterminated triple-quoted string".into()
        } else {
            "unterminated string".into()
        })
    }

    /// Decode one escape after its leading backslash. Shared by all non-raw literals.
    fn read_string_escape(&mut self) -> Result<StringEscape, String> {
        let marker = self.consume_char().ok_or("unterminated escape")?;
        let character = match marker {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'a' => '\u{7}',
            'b' => '\u{8}',
            'f' => '\u{c}',
            'v' => '\u{b}',
            '"' => '"',
            '\'' => '\'',
            '\\' => '\\',
            '{' => '{',
            '}' => '}',
            '\n' => return Ok(StringEscape::Continuation),
            '\r' => {
                if self.peek_char() == Some('\n') {
                    self.consume_char();
                }
                return Ok(StringEscape::Continuation);
            }
            'x' => return Ok(StringEscape::Byte(self.read_escape_hex(2, "\\x")? as u8)),
            '0'..='7' => {
                let mut value = u16::from(marker as u8 - b'0');
                for _ in 0..2 {
                    if let Some(ch @ '0'..='7') = self.peek_char() {
                        self.consume_char();
                        value = value * 8 + u16::from(ch as u8 - b'0');
                    } else {
                        break;
                    }
                }
                return Ok(StringEscape::Octal(value));
            }
            'u' | 'U' => {
                let value = if marker == 'u' && self.peek_char() == Some('{') {
                    self.consume_char();
                    let mut value = 0u32;
                    let mut digits = 0usize;
                    loop {
                        match self.peek_char() {
                            Some('}') if digits > 0 => { self.consume_char(); break; }
                            Some(ch) if ch.is_ascii_hexdigit() && digits < 6 => {
                                self.consume_char();
                                value = value * 16 + ch.to_digit(16).unwrap_or(0);
                                digits += 1;
                            }
                            _ => return Err("invalid \\u{...} escape: expected 1 to 6 hexadecimal digits and '}'".into()),
                        }
                    }
                    value
                } else {
                    self.read_escape_hex(
                        if marker == 'u' { 4 } else { 8 },
                        if marker == 'u' { "\\u" } else { "\\U" },
                    )?
                };
                char::from_u32(value)
                    .ok_or_else(|| format!("invalid Unicode scalar value U+{value:04X}"))?
            }
            'N' => {
                if self.consume_char() != Some('{') {
                    return Err("invalid \\N escape: expected '{'".into());
                }
                let mut name = String::new();
                loop {
                    match self.peek_char() {
                        Some('}') => {
                            self.consume_char();
                            break;
                        }
                        Some(ch) if !matches!(ch, '"' | '\n' | '\r') => {
                            name.push(ch);
                            self.consume_char();
                        }
                        _ => return Err("unterminated \\N{...} escape".into()),
                    }
                }
                if name.is_empty() {
                    return Err("empty Unicode character name in \\N{...}".into());
                }
                unicode_names2::character(&name)
                    .ok_or_else(|| format!("unknown Unicode character name '{name}'"))?
            }
            other => return Ok(StringEscape::Unknown(other)),
        };
        Ok(StringEscape::Character(character))
    }

    fn read_escape_hex(&mut self, digits: usize, marker: &str) -> Result<u32, String> {
        let mut value = 0u32;
        for _ in 0..digits {
            match self.consume_char() {
                Some(ch) if ch.is_ascii_hexdigit() => {
                    value = value * 16 + ch.to_digit(16).unwrap_or(0)
                }
                Some(_) => {
                    return Err(format!(
                        "invalid {marker} escape: expected {digits} hexadecimal digits"
                    ))
                }
                None => return Err(format!("unterminated {marker} escape")),
            }
        }
        Ok(value)
    }

    /// 字节字面量 `b"..."` — token 值为 Latin-1（每字节一个 char）。
    fn read_bytes_string(&mut self, line: usize, col: usize) -> Token {
        self.pos += 'b'.len_utf8();
        self.column += 1;
        self.consume_char(); // 起始引号
        let mut bytes: Vec<u8> = Vec::new();
        while let Some(ch) = self.peek_char() {
            if ch == '"' {
                self.consume_char();
                let encoded: String = bytes
                    .iter()
                    .map(|&b| {
                        char::from_u32(u32::from(b)).expect(
                            "byte value 0-255 is always a valid char (theoretically unreachable)",
                        )
                    })
                    .collect();
                return Token::new(TokenKind::BytesLiteral, encoded, line, col);
            }
            if ch == '\n' {
                return Token::new(TokenKind::Mismatch, "unterminated bytes literal", line, col);
            }
            if ch == '\\' {
                self.consume_char();
                if let Err(message) = self
                    .read_string_escape()
                    .and_then(|escape| escape.append_bytes(&mut bytes))
                {
                    return Token::new(TokenKind::Mismatch, message, line, col);
                }
                continue;
            }
            if !ch.is_ascii() {
                return Token::new(
                    TokenKind::Mismatch,
                    "non-ASCII byte in bytes literal (use \\xHH)",
                    line,
                    col,
                );
            }
            bytes.push(ch as u8);
            self.consume_char();
        }
        Token::new(TokenKind::Mismatch, "unterminated bytes literal", line, col)
    }

    fn read_fstring(&mut self, line: usize, col: usize) -> Token {
        self.pos += 'f'.len_utf8();
        self.column += 1;
        self.consume_char(); // 起始引号
        match self.read_fstring_body(false) {
            Ok((out, interp_locs)) => {
                let mut token = Token::new(TokenKind::FStringLiteral, out, line, col);
                token.fstring_interp_locs = interp_locs;
                token
            }
            Err((msg, err_loc)) => match err_loc {
                Some((l, c)) => Token::new(TokenKind::Mismatch, msg, l, c),
                None => Token::new(TokenKind::Mismatch, msg, line, col),
            },
        }
    }

    fn read_fstring_triple(&mut self, line: usize, col: usize) -> Token {
        self.pos += 'f'.len_utf8();
        self.column += 1;
        self.pos += 3;
        self.column += 3;
        match self.read_fstring_body(true) {
            Ok((out, interp_locs)) => {
                let mut token = Token::new(TokenKind::FStringLiteral, out, line, col);
                token.fstring_interp_locs = interp_locs;
                token
            }
            Err((msg, err_loc)) => match err_loc {
                Some((l, c)) => Token::new(TokenKind::Mismatch, msg, l, c),
                None => Token::new(TokenKind::Mismatch, msg, line, col),
            },
        }
    }

    /// 返回 f-string 内容与每个真实插值 `{` 的绝对位置。
    /// 字面转义会解码进内容（转义产生的花括号写成 `{{`），因此插值体
    /// 在内容里逐字保留、但整体偏移不可靠；插值内的解析错误须用这里
    /// 记录的绝对位置映射回源文件。
    /// 错误为 `(消息, 出错位置)`；插值扫描失败时指向该插值的 `{`，
    /// 其余（未闭合的 f-string 本体）用 `None` 由调用方退回 token 起点。
    fn read_fstring_body(&mut self, triple: bool) -> Result<FStringBody, FStringBodyError> {
        let mut out = String::new();
        let mut interp_locs = Vec::new();
        while let Some(ch) = self.peek_char() {
            if triple {
                if self.source[self.pos..].starts_with("\"\"\"") {
                    self.pos += 3;
                    self.column += 3;
                    return Ok((out, interp_locs));
                }
            } else if ch == '"' {
                self.consume_char();
                return Ok((out, interp_locs));
            } else if ch == '\n' {
                return Err(("unterminated f-string".into(), None));
            }
            if ch == '\\' {
                self.consume_char();
                self.read_string_escape()
                    .map_err(|m| (m, None))?
                    .append_text(&mut out, true);
                continue;
            }
            if ch == '{' {
                let open_loc = (self.line, self.column);
                self.consume_char();
                out.push('{');
                if self.peek_char() == Some('{') {
                    self.consume_char();
                    out.push('{');
                } else {
                    interp_locs.push(open_loc);
                    let end = super::string_literals::interpolation_end(&self.source, self.pos)
                        .map_err(|m| (m, Some(open_loc)))?;
                    // Keep the expression's strings and escapes as source code.
                    // Only the surrounding literal text is decoded in this pass.
                    out.push_str(&self.source[self.pos..=end]);
                    while self.pos <= end {
                        self.consume_char();
                    }
                }
                continue;
            }
            out.push(ch);
            self.consume_char();
        }
        Err((
            if triple {
                "unterminated triple-quoted f-string".into()
            } else {
                "unterminated f-string".into()
            },
            None,
        ))
    }

    fn read_number(&mut self, line: usize, col: usize) -> Token {
        let start = self.pos;
        let negative = if self.peek_char() == Some('-') {
            self.consume_char();
            true
        } else if self.peek_char() == Some('+') {
            self.consume_char();
            false
        } else {
            false
        };
        // 0x / 0b 前缀；其它 `0字母` 给出明确词法错误（勿拆成 `0` + 标识符误入装饰器）。
        if self.peek_char() == Some('0') {
            let next = self.source[self.pos + 1..].chars().next();
            match next {
                Some('x' | 'X') => {
                    return self.read_radix_literal(line, col, negative, "hex", "0x", 16);
                }
                Some('b' | 'B') => {
                    return self.read_radix_literal(line, col, negative, "binary", "0b", 2);
                }
                Some(c) if c.is_ascii_alphabetic() => {
                    // `0i32` / `0u64` 等定宽后缀合法；仅拒绝真正的非法前缀（如 `0z`）。
                    let after_zero = &self.source[self.pos + 1..];
                    let mut end = 0;
                    for (i, ch) in after_zero.char_indices() {
                        if ch.is_ascii_alphanumeric() {
                            end = i + ch.len_utf8();
                        } else {
                            break;
                        }
                    }
                    let candidate = &after_zero[..end];
                    if !crate::sized::LITERAL_SUFFIXES.contains(&candidate) {
                        return Token::new(
                            TokenKind::Mismatch,
                            format!(
                                "unsupported numeric prefix '0{c}'; use 0x/0b, a sized suffix like 0i32, or a decimal literal"
                            ),
                            line,
                            col,
                        );
                    }
                    // 合法后缀：落入下方数字体 + 后缀扫描。
                }
                _ => {}
            }
        }
        self.consume_ascii_digits();
        if self.peek_char() == Some('.') {
            self.consume_char();
            let frac_start = self.pos;
            self.consume_ascii_digits();
            self.consume_repeating_suffix(self.pos > frac_start);
        }
        if matches!(self.peek_char(), Some('e' | 'E')) {
            self.consume_char();
            if matches!(self.peek_char(), Some('+' | '-')) {
                self.consume_char();
            }
            self.consume_ascii_digits();
        }
        let text = self.source[start..self.pos].to_string();
        // 定宽后缀：`1i32`、`3.14f64`（较长优先）
        let saved = self.pos;
        let saved_col = self.column;
        if let Some(ch) = self.peek_char() {
            if ch.is_ascii_alphabetic() {
                let suf_start = self.pos;
                while matches!(self.peek_char(), Some(c) if c.is_ascii_alphanumeric()) {
                    self.consume_char();
                }
                let suf = &self.source[suf_start..self.pos];
                if crate::sized::LITERAL_SUFFIXES.contains(&suf) {
                    let full = self.source[start..self.pos].to_string();
                    return Token::new(TokenKind::NumLiteral, full, line, col);
                }
                self.pos = saved;
                self.column = saved_col;
            }
        }
        Token::new(TokenKind::NumLiteral, text, line, col)
    }

    /// 读取 `0x` / `0b` 字面量；进入时 `self.pos` 指向 `0`，可选符号已消费。
    fn read_radix_literal(
        &mut self,
        line: usize,
        col: usize,
        negative: bool,
        kind: &str,
        prefix: &str,
        radix: u32,
    ) -> Token {
        self.consume_char(); // '0'
        self.consume_char(); // 'x' / 'b'
        let digits_start = self.pos;
        while matches!(self.peek_char(), Some(c) if c.is_digit(radix)) {
            self.consume_char();
        }
        if self.pos == digits_start {
            return Token::new(
                TokenKind::Mismatch,
                format!("{kind} literal needs at least one digit after {prefix}"),
                line,
                col,
            );
        }
        let digits = &self.source[digits_start..self.pos];
        let Some(value) = num_bigint::BigInt::parse_bytes(digits.as_bytes(), radix) else {
            return Token::new(
                TokenKind::Mismatch,
                format!("invalid {kind} literal: {prefix}{digits}"),
                line,
                col,
            );
        };
        let value = if negative { -value } else { value };
        // 与十进制字面量共用同一份后缀表；未知后缀不吞掉，交回标识符扫描。
        let saved = self.pos;
        let saved_col = self.column;
        let mut suffix = "";
        if let Some(ch) = self.peek_char() {
            if ch.is_ascii_alphabetic() {
                let suf_start = self.pos;
                while matches!(self.peek_char(), Some(c) if c.is_ascii_alphanumeric()) {
                    self.consume_char();
                }
                let candidate = &self.source[suf_start..self.pos];
                if crate::sized::LITERAL_SUFFIXES.contains(&candidate) {
                    suffix = candidate;
                } else {
                    self.pos = saved;
                    self.column = saved_col;
                }
            }
        }
        Token::new(TokenKind::NumLiteral, format!("{value}{suffix}"), line, col)
    }

    /// 无限循环小数后缀：`123.12(34)...` 或 `123.1234...`（末位循环）。
    /// 只有尾随 `...` 或完整 `(digits)...` 才并入数字 token。
    fn consume_repeating_suffix(&mut self, has_fraction_digits: bool) {
        if has_fraction_digits && self.source[self.pos..].starts_with("...") {
            self.pos += 3;
            self.column += 3;
            return;
        }
        if self.peek_char() != Some('(') {
            return;
        }
        let rest = &self.source[self.pos + 1..];
        let digit_count = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digit_count == 0 || !rest[digit_count..].starts_with(")...") {
            return;
        }
        let consumed = 1 + digit_count + ")...".len();
        self.pos += consumed;
        self.column += consumed;
    }

    fn consume_ascii_digits(&mut self) {
        while matches!(self.peek_char(), Some(c) if c.is_ascii_digit()) {
            self.consume_char();
        }
    }

    fn read_ident(&mut self, line: usize, col: usize) -> Token {
        let start = self.pos;
        self.consume_char();
        while self.identifier_continues_here() {
            self.consume_char();
        }
        let text = &self.source[start..self.pos];
        let kind = keyword_or_ident(text);
        Token::new(kind, text.to_string(), line, col)
    }

    fn identifier_continues_at(&self, offset: usize) -> bool {
        let idx = self.pos + offset;
        if idx >= self.source.len() {
            return false;
        }
        self.source[idx..]
            .chars()
            .next()
            .is_some_and(is_ident_continue)
    }

    fn identifier_continues_here(&self) -> bool {
        self.peek_char().is_some_and(is_ident_continue)
    }
}

pub(crate) fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic()
}

pub(crate) fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::TokenKind;

    #[test]
    fn lex_basic() {
        let tokens = Lexer::new("let x = 42\n").tokenize().unwrap();
        assert_eq!(tokens[0].kind, TokenKind::KwLet);
        assert_eq!(tokens[1].value, "x");
        assert_eq!(tokens[2].kind, TokenKind::Assign);
        assert_eq!(tokens[3].value, "42");
    }

    #[test]
    fn lex_string_and_ops() {
        let tokens = Lexer::new(r#""hi" == "hi""#).tokenize().unwrap();
        assert_eq!(tokens[0].kind, TokenKind::StringLiteral);
        assert_eq!(tokens[1].kind, TokenKind::EqEq);
    }

    #[test]
    fn lex_subtraction_not_negative_literal() {
        let kinds: Vec<_> = Lexer::new("fib(n-1)")
            .tokenize()
            .unwrap()
            .into_iter()
            .filter(|t| t.kind != TokenKind::End)
            .map(|t| t.kind)
            .collect();
        assert_eq!(
            kinds,
            vec![
                TokenKind::Identifier,
                TokenKind::LParen,
                TokenKind::Identifier,
                TokenKind::Minus,
                TokenKind::NumLiteral,
                TokenKind::RParen,
            ]
        );
    }

    #[test]
    fn lex_unary_minus_still_works() {
        let kinds: Vec<_> = Lexer::new("x = -1")
            .tokenize()
            .unwrap()
            .into_iter()
            .filter(|t| !matches!(t.kind, TokenKind::End | TokenKind::Newline))
            .map(|t| t.kind)
            .collect();
        assert_eq!(
            kinds,
            vec![
                TokenKind::Identifier,
                TokenKind::Assign,
                TokenKind::NumLiteral,
            ]
        );
        assert_eq!(
            Lexer::new("-1").tokenize().unwrap().first().unwrap().value,
            "-1"
        );
    }
}
