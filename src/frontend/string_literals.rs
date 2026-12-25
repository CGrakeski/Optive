//! Shared boundary scanning for f-string interpolation. Escapes in literal text
//! are decoded by the lexer; expressions are preserved and parsed independently.
//! Interpolation bodies are scanned with the real lexer so comments, strings,
//! nested f-strings and `#` macro delimiters follow the language's token rules.

use super::lexer::Lexer;
use super::token::TokenKind;

fn lex_error_message(error: crate::error::LexError) -> String {
    match error {
        crate::error::LexError::Message { message, .. } => message,
    }
}

/// `start` is the byte immediately after `{`; returns the matching `}` byte.
pub(crate) fn interpolation_end(source: &str, start: usize) -> Result<usize, String> {
    let rest = &source[start..];
    let mut lexer = Lexer::new_at(rest, 1, 1);
    let mut depth = 0usize;
    let mut brace_depth = 0usize;
    loop {
        let Some((token_start, token_end, tok)) = lexer
            .next_spanned_token_lenient()
            .map_err(lex_error_message)?
        else {
            return Err("unclosed '{' in f-string".into());
        };
        match tok.kind {
            TokenKind::LParen | TokenKind::LBracket => depth += 1,
            TokenKind::RParen | TokenKind::RBracket => depth = depth.saturating_sub(1),
            TokenKind::LBrace => {
                depth += 1;
                brace_depth += 1;
            }
            TokenKind::RBrace => {
                if brace_depth == 0 {
                    return Ok(start + token_start);
                }
                brace_depth -= 1;
                depth = depth.saturating_sub(1);
            }
            TokenKind::Colon if depth == 0 => {
                return format_spec_end(rest, token_end).map(|end| start + end);
            }
            _ => {}
        }
    }
}

/// 格式说明符是原始文本（填充符可为任意字符）；只把 `{...}` 嵌套字段
/// 交回真实 lexer 扫描，直到当前插值最外层的 `}`。
fn format_spec_end(source: &str, start: usize) -> Result<usize, String> {
    let bytes = source.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                i = interpolation_end(source, i + 1)? + 1;
            }
            b'}' => return Ok(i),
            _ => {
                let ch = source[i..]
                    .chars()
                    .next()
                    .ok_or_else(|| "unclosed '{' in f-string".to_string())?;
                i += ch.len_utf8();
            }
        }
    }
    Err("unclosed '{' in f-string".into())
}

/// 在 `{...}` 插值体内寻找顶层的 `:` 格式说明符分隔（`{expr:spec}`）。
/// 复用真实 lexer 的 token 流跳过嵌套括号、字符串、注释与嵌套 f-string；
/// 返回 `(表达式源码, 说明符源码)`。
pub(crate) fn split_format_spec(inner: &str) -> Option<(&str, &str)> {
    let mut lexer = Lexer::new(inner);
    let mut depth = 0usize;
    loop {
        match lexer.next_spanned_token_lenient() {
            Ok(Some((start, end, tok))) => match tok.kind {
                TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                    depth = depth.saturating_sub(1);
                }
                TokenKind::Colon if depth == 0 => {
                    return Some((&inner[..start], &inner[end..]));
                }
                _ => {}
            },
            Ok(None) | Err(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::split_format_spec;

    #[test]
    fn split_format_spec_ignores_colons_in_comments_and_strings() {
        assert_eq!(split_format_spec("1 /* : */ + 2"), None);
        assert_eq!(split_format_spec("1 // :\n + 2"), None);
        assert_eq!(split_format_spec("\"\"\"a\":b\"\"\""), None);
        assert_eq!(split_format_spec("f\"{x}\":y"), Some(("f\"{x}\"", "y")));
    }

    #[test]
    fn split_format_spec_respects_nested_brackets_and_macro_hashes() {
        assert_eq!(split_format_spec("{1: 2}"), None);
        assert_eq!(split_format_spec("m#{x}#:s"), Some(("m#{x}#", "s")));
        assert_eq!(split_format_spec("x:@>5"), Some(("x", "@>5")));
    }
}
