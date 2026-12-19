use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    End,
    Identifier,
    NumLiteral,
    StringLiteral,
    FStringLiteral,
    BytesLiteral,

    KwLet,
    KwVar,
    KwConst,
    KwFunc,
    KwGen,
    KwFriend,
    KwDo,
    KwReturn,
    KwIf,
    KwElif,
    KwElse,
    KwAnd,
    KwOr,
    KwNot,
    KwLoop,
    KwWhile,
    KwBreak,
    KwContinue,
    KwDefer,
    KwImport,
    KwUse,
    KwAs,
    KwIntern,
    KwExport,
    KwWith,
    KwMake,
    KwFor,
    KwIn,
    KwIs,
    KwThen,
    KwHandle,
    KwGo,
    KwPar,
    KwSnap,
    KwAwait,
    KwSelect,
    KwYield,
    KwSuspend,
    KwVariant,
    KwEnum,
    KwStruct,
    KwProtocol,
    KwMacro,
    KwQuote,
    KwTyped,
    KwMatch,
    KwCase,
    KwTry,
    KwCatch,
    KwThrow,
    KwDel,
    KwOutside,
    KwOverload,
    Placeholder,
    Ellipsis,

    Plus,
    Minus,
    Star,
    /// `**` — 幂运算、关键字参数展开 / `**kwargs` 形参。
    StarStar,
    Slash,
    Percent,
    Ampersand,
    Caret,
    Tilde,
    Bang,
    Question,
    EqEq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    /// `<<`
    LtLt,
    /// `>>`
    GtGt,
    Comma,
    Dot,
    Colon,
    ColonEq,
    ColonColon,
    Arrow,
    FatArrow,
    Pipe,
    Bar,
    Assign,

    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Newline,
    /// `#`：宏原始界定符标记。单个 `#` 一个 token；
    /// 与 `{` / `}` 的配对、个数的计数完全由 parser 负责。
    Hash,
    /// `// ...` 行注释（`value` 为 `//` 之后的文本，不含换行）。
    LineComment,
    /// `/* ... */` 块注释（`value` 为 `/*` 与 `*/` 之间的文本）。
    BlockComment,
    Mismatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub value: String,
    pub line: usize,
    pub column: usize,
    /// f-string 中每个真实插值 `{` 的绝对源码位置（按出现顺序）。
    /// 插值体在 raw 中逐字保留，但字面转义会被解码，raw 偏移无法反推
    /// 源码行列；插值内的解析错误要靠这些位置映射回源文件。
    /// 仅 `FStringLiteral` token 使用，其余为空。
    pub fstring_interp_locs: Vec<(usize, usize)>,
}

impl Token {
    pub fn new(kind: TokenKind, value: impl Into<String>, line: usize, column: usize) -> Self {
        Self {
            kind,
            value: value.into(),
            line,
            column,
            fstring_interp_locs: Vec::new(),
        }
    }
}

impl fmt::Display for TokenKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

/// 语言关键字的单一列表；词法器与编辑器服务共同使用。
pub const KEYWORDS: &[&str] = &[
    "let", "var", "const", "func", "gen", "friend", "do", "return", "if", "elif", "else", "and",
    "or", "not", "loop", "while", "break", "continue", "defer", "import", "use", "as", "intern",
    "export", "with", "make", "for", "in", "is", "then", "handle", "go", "par", "snap", "await",
    "select", "yield", "suspend", "variant", "enum", "struct", "protocol", "macro", "quote",
    "typed", "match", "case", "try", "catch", "throw", "del", "outside", "overload",
];

#[must_use]
pub fn keyword_or_ident(text: &str) -> TokenKind {
    match text {
        "let" => TokenKind::KwLet,
        "var" => TokenKind::KwVar,
        "const" => TokenKind::KwConst,
        "func" => TokenKind::KwFunc,
        "gen" => TokenKind::KwGen,
        "friend" => TokenKind::KwFriend,
        "do" => TokenKind::KwDo,
        "return" => TokenKind::KwReturn,
        "if" => TokenKind::KwIf,
        "elif" => TokenKind::KwElif,
        "else" => TokenKind::KwElse,
        "and" => TokenKind::KwAnd,
        "or" => TokenKind::KwOr,
        "not" => TokenKind::KwNot,
        "loop" => TokenKind::KwLoop,
        "while" => TokenKind::KwWhile,
        "break" => TokenKind::KwBreak,
        "continue" => TokenKind::KwContinue,
        "defer" => TokenKind::KwDefer,
        "import" => TokenKind::KwImport,
        "use" => TokenKind::KwUse,
        "as" => TokenKind::KwAs,
        "intern" => TokenKind::KwIntern,
        "export" => TokenKind::KwExport,
        "with" => TokenKind::KwWith,
        "make" => TokenKind::KwMake,
        "for" => TokenKind::KwFor,
        "in" => TokenKind::KwIn,
        "is" => TokenKind::KwIs,
        "then" => TokenKind::KwThen,
        "handle" => TokenKind::KwHandle,
        "go" => TokenKind::KwGo,
        "par" => TokenKind::KwPar,
        "snap" => TokenKind::KwSnap,
        "await" => TokenKind::KwAwait,
        "select" => TokenKind::KwSelect,
        "yield" => TokenKind::KwYield,
        "suspend" => TokenKind::KwSuspend,
        "variant" => TokenKind::KwVariant,
        "enum" => TokenKind::KwEnum,
        "struct" => TokenKind::KwStruct,
        "protocol" => TokenKind::KwProtocol,
        "macro" => TokenKind::KwMacro,
        "quote" => TokenKind::KwQuote,
        "typed" => TokenKind::KwTyped,
        "match" => TokenKind::KwMatch,
        "case" => TokenKind::KwCase,
        "try" => TokenKind::KwTry,
        "catch" => TokenKind::KwCatch,
        "throw" => TokenKind::KwThrow,
        "del" => TokenKind::KwDel,
        "outside" => TokenKind::KwOutside,
        "overload" => TokenKind::KwOverload,
        _ => TokenKind::Identifier,
    }
}
