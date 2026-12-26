#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
mod common;

use common::{assert_bool, assert_text, kinds};
use optive::{InputStatus, TokenKind, lexer::input_status, tokenize};

macro_rules! assert_kinds {
    ($src:expr, $($k:ident),+ $(,)?) => {
        assert_eq!(
            kinds($src),
            vec![$(TokenKind::$k),+],
            "source: {}",
            $src
        );
    };
}

#[test]
fn lex_let_var_assign() {
    assert_kinds!("let x = 1", KwLet, Identifier, Assign, NumLiteral);
}

#[test]
fn lex_var_keyword() {
    assert_kinds!("var y = 2", KwVar, Identifier, Assign, NumLiteral);
}

#[test]
fn lex_const() {
    assert_kinds!("const z = 3", KwConst, Identifier, Assign, NumLiteral);
}

#[test]
fn lex_func() {
    assert_kinds!("func f()", KwFunc, Identifier, LParen, RParen);
}

#[test]
fn lex_if_else() {
    assert_kinds!("if else elif", KwIf, KwElse, KwElif);
}

#[test]
fn lex_while_for_in() {
    assert_kinds!("while for in", KwWhile, KwFor, KwIn);
}

#[test]
fn lex_struct_typed() {
    assert_kinds!("struct typed", KwStruct, KwTyped);
}

#[test]
fn lex_match_case() {
    assert_kinds!("match case", KwMatch, KwCase);
}

#[test]
fn lex_try_catch_throw() {
    assert_kinds!("try catch throw", KwTry, KwCatch, KwThrow);
}

#[test]
fn lex_and_or_not() {
    assert_kinds!("and or not", KwAnd, KwOr, KwNot);
}

#[test]
fn lex_import_as_and_use_is_identifier() {
    assert_kinds!("import as", KwImport, KwAs);
    assert_kinds!("use", Identifier);
}

#[test]
fn lex_bytes_literal() {
    assert_kinds!(r#"b"hi""#, BytesLiteral);
}

#[test]
fn lex_list_is_identifier() {
    assert_kinds!("list", Identifier);
}

#[test]
fn lex_do_macro_quote() {
    assert_kinds!("do macro quote", KwDo, KwMacro, KwQuote);
}

#[test]
fn lex_operators_arithmetic() {
    assert_kinds!("+ - * / %", Plus, Minus, Star, Slash, Percent);
}

#[test]
fn lex_operators_bitwise() {
    assert_kinds!("& | ^ ~ << >>", Ampersand, Bar, Caret, Tilde, LtLt, GtGt);
}

#[test]
fn lex_operators_compare() {
    assert_kinds!("== != < > <= >=", EqEq, Ne, Lt, Gt, Le, Ge);
}

#[test]
fn lex_operators_assign_arrow() {
    assert_kinds!("= -> =>", Assign, Arrow, FatArrow);
}

#[test]
fn lex_pipe_and_bar() {
    assert_kinds!("|> |", Pipe, Bar);
}

#[test]
fn lex_colon_coloncolon() {
    assert_kinds!(": ::", Colon, ColonColon);
}

#[test]
fn lex_brackets() {
    assert_kinds!(
        "() {} []", LParen, RParen, LBrace, RBrace, LBracket, RBracket
    );
}

#[test]
fn lex_placeholder() {
    assert_kinds!("_", Placeholder);
}

#[test]
fn lex_ellipsis() {
    assert_kinds!("...", Ellipsis);
    assert_kinds!("{...}", LBrace, Ellipsis, RBrace);
}

#[test]
fn lex_true_false_none_as_ident() {
    let k = kinds("true false none");
    assert_eq!(k.len(), 3);
    assert!(k.iter().all(|t| *t == TokenKind::Identifier));
}

#[test]
fn lex_integer_positive() {
    assert_kinds!("42", NumLiteral);
    assert_eq!(common::tokens("42")[0].value, "42");
}

#[test]
fn lex_integer_negative() {
    assert_kinds!("-7", NumLiteral);
}

#[test]
fn lex_decimal() {
    assert_kinds!("3.14", NumLiteral);
}

#[test]
fn lex_decimal_leading_dot() {
    assert_kinds!(".5", NumLiteral);
}

#[test]
fn lex_leading_dot_after_complete_expr_is_member_dot() {
    assert_kinds!("a.1", Identifier, Dot, NumLiteral);
    assert_kinds!("a .1", Identifier, Dot, NumLiteral);
    assert_kinds!("(x).1", LParen, Identifier, RParen, Dot, NumLiteral);
    assert_kinds!("x+.1", Identifier, Plus, NumLiteral);
}

#[test]
fn lex_scientific_notation() {
    assert_kinds!("1.5e1", NumLiteral);
    assert_kinds!("1e-3", NumLiteral);
}

#[test]
fn lex_string_empty() {
    assert_kinds!(r#""""#, StringLiteral);
}

#[test]
fn lex_string_with_escapes() {
    let t = common::tokens(r#""a\n\t""#);
    assert_eq!(t[0].kind, TokenKind::StringLiteral);
    assert_eq!(t[0].value, "a\n\t");
}

#[test]
fn lex_string_hex_escape() {
    let t = common::tokens(r#""\x41\x42\x00""#);
    assert_eq!(t[0].kind, TokenKind::StringLiteral);
    assert_eq!(t[0].value, "AB\0");
}

#[test]
fn lex_string_hex_escape_invalid() {
    let err = optive::tokenize(r#""\xGG""#).expect_err("expected lex error");
    let msg = err.to_string();
    assert!(msg.contains("\\x") || msg.contains("invalid"), "msg={msg}");
}

#[test]
fn lex_string_concat_ops() {
    assert_kinds!(r#""hi" + "!""#, StringLiteral, Plus, StringLiteral);
}

#[test]
fn lex_line_comment() {
    assert_kinds!(
        "let x = 1 // comment\nlet y = 2",
        KwLet,
        Identifier,
        Assign,
        NumLiteral,
        KwLet,
        Identifier,
        Assign,
        NumLiteral
    );
}

#[test]
fn lex_block_comment() {
    assert_kinds!(
        "let a = 1 /* block */ + 2",
        KwLet,
        Identifier,
        Assign,
        NumLiteral,
        Plus,
        NumLiteral
    );
}

#[test]
fn lex_block_comment_multiline() {
    assert_kinds!("1 /* a\nb */ 2", NumLiteral, NumLiteral);
}

#[test]
fn lex_whitespace_separators() {
    assert_kinds!("  let\t x  =  1  ", KwLet, Identifier, Assign, NumLiteral);
}

#[test]
fn lex_newline_present_in_raw_tokens() {
    let all = common::tokens("1\n+\n2");
    assert!(all.iter().any(|t| t.kind == TokenKind::Newline));
}

#[test]
fn lex_unicode_identifier() {
    assert_kinds!("变量", Identifier);
}

#[test]
fn lex_underscore_ident() {
    assert_kinds!("_foo", Identifier);
}

#[test]
fn lex_friend_func() {
    assert_kinds!("friend func", KwFriend, KwFunc);
}

#[test]
fn lex_outside_overload() {
    assert_kinds!("outside overload", KwOutside, KwOverload);
}

#[test]
fn lex_with_make() {
    assert_kinds!("with make", KwWith, KwMake);
}

#[test]
fn lex_export_and_intern_is_identifier() {
    assert_kinds!("intern export", Identifier, KwExport);
}

#[test]
fn lex_del() {
    assert_kinds!("del", KwDel);
}

#[test]
fn lex_bang_operator() {
    assert_kinds!("!", Bang);
}

#[test]
fn lex_comma_dot() {
    assert_kinds!(",.", Comma, Dot);
}

#[test]
fn lex_multiple_statements_newlines() {
    assert_kinds!(
        "let a = 1\nlet b = 2",
        KwLet,
        Identifier,
        Assign,
        NumLiteral,
        KwLet,
        Identifier,
        Assign,
        NumLiteral
    );
}

#[test]
fn lex_err_unterminated_string() {
    assert!(tokenize("\"hello").is_err());
}

#[test]
fn incomplete_input_tracks_comments_and_literal_flavors() {
    for source in [
        "/* waiting",
        r#"r"waiting"#,
        r#"f"value {x}"#,
        r#"b"waiting"#,
        r#""""waiting"#,
        r#"r"""waiting"#,
        r#"f"""waiting"#,
    ] {
        assert_eq!(
            input_status(source),
            InputStatus::Incomplete,
            "source: {source}"
        );
    }
    for source in [
        "/* done */",
        r#"r"done""#,
        r#"f"value {x}""#,
        r#"b"done""#,
        r#""""done""""#,
        r#"r"""done""""#,
        r#"f"""done""""#,
        r#"r"hash # still string""#,
    ] {
        assert_eq!(
            input_status(source),
            InputStatus::Complete,
            "source: {source}"
        );
    }
    assert_eq!(
        input_status(r#"r"hash # still"#),
        InputStatus::Incomplete,
        "hash inside an open raw string must not start a line comment"
    );
}

#[test]
fn lex_err_unclosed_string_newline() {
    assert!(tokenize("\"hello\n").is_err());
}

#[test]
fn lex_err_unknown_char() {
    assert!(tokenize("@").is_err());
}

#[test]
fn lex_err_unknown_char_in_expr() {
    assert!(tokenize("1 @ 2").is_err());
}

#[test]
fn lex_longest_match_arrow() {
    assert_kinds!("->", Arrow);
    assert_kinds!("=>", FatArrow);
}

#[test]
fn lex_longest_match_pipe() {
    assert_kinds!("|>", Pipe);
}

#[test]
fn lex_longest_match_coloncolon() {
    assert_kinds!("::", ColonColon);
}

#[test]
fn lex_zero_sized_suffix() {
    // B1：`0i32` 是合法定宽字面量，不是非法 `0i` 前缀。
    assert_kinds!("0i32", NumLiteral);
    assert_kinds!("0u64", NumLiteral);
    assert_kinds!("8i32", NumLiteral);
}

#[test]
fn lex_repeating_decimal_literals() {
    assert_kinds!("123.123(1234)...", NumLiteral);
    assert_kinds!("123.1234...", NumLiteral);
    assert_kinds!("0.(3)...", NumLiteral);
    assert_kinds!("-12.(3)...", NumLiteral);
    assert_kinds!(".5...", NumLiteral);
    let toks = tokenize("123.123(1234)...").expect("lex");
    let lit = toks
        .iter()
        .find(|t| t.kind == TokenKind::NumLiteral)
        .expect("num");
    assert_eq!(lit.value, "123.123(1234)...");
    // 缺少完整 `...` 时不应吞掉括号或额外点号。
    assert_kinds!("1.2(3)", NumLiteral, LParen, NumLiteral, RParen);
    assert_kinds!("1.2....", NumLiteral, Dot);
}

#[test]
fn lex_signed_hex_and_binary() {
    let toks = tokenize("-0x10").expect("lex");
    let lit = toks
        .iter()
        .find(|t| t.kind == TokenKind::NumLiteral)
        .expect("num");
    assert_eq!(lit.value, "-16");
    let toks = tokenize("-0b1010").expect("lex");
    let lit = toks
        .iter()
        .find(|t| t.kind == TokenKind::NumLiteral)
        .expect("num");
    assert_eq!(lit.value, "-10");
    let toks = tokenize("0x10").expect("lex");
    let lit = toks
        .iter()
        .find(|t| t.kind == TokenKind::NumLiteral)
        .expect("num");
    assert_eq!(lit.value, "16");
}

#[test]
fn lex_radix_literals_use_arbitrary_precision_and_sized_suffixes() {
    let literal = |source: &str| {
        tokenize(source)
            .expect("lex")
            .into_iter()
            .find(|t| t.kind == TokenKind::NumLiteral)
            .expect("num")
    };
    assert_eq!(literal("0x8000000000000000").value, "9223372036854775808");
    assert_eq!(literal("-0x8000000000000000").value, "-9223372036854775808");
    assert_eq!(literal("0x10u64").value, "16u64");
    assert_eq!(literal("0b1010i32").value, "10i32");
    assert_eq!(literal("-0x10i64").value, "-16i64");
}

#[test]
fn radix_literals_evaluate_to_bigints_and_sized_values() {
    assert_eq!(common::num("0x8000000000000000"), "9223372036854775808");
    assert_eq!(common::num("-0x8000000000000000"), "-9223372036854775808");
    assert_text("type(0x10u64)", "u64");
    assert_bool("0x10u64 == 16u64", true);
}

#[test]
fn input_status_reuses_lexer_for_fstring_interpolations() {
    for source in [
        r#"f"{ "(" }""#,
        r#"f"{m#{1}#}""#,
        r#"f"{1 /* : */ + 2}""#,
        "f\"{f\"{ \"}\" }\"}\"",
    ] {
        assert_eq!(
            input_status(source),
            InputStatus::Complete,
            "source: {source}"
        );
    }
    for source in [r#"f"{ "(" "#, r#"f"{1 /* waiting"#, "f\"{f\"{ \"}\" }"] {
        assert_eq!(
            input_status(source),
            InputStatus::Incomplete,
            "source: {source}"
        );
    }
}
