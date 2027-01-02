//! Syntax highlighting for fenced code blocks.
//!
//! A small hand-written lexer per language, one line at a time. Each call
//! takes the state left by the line above (inside a block comment, a
//! multi-line string, an HTML tag ...) and returns the state for the line
//! below, so the editor only has to lex the lines it draws plus the lines
//! between them and the nearest line whose state it already knows. There is
//! no grammar to load and nothing to allocate besides the span list, which
//! keeps typing, opening and scrolling as fast as without highlighting.
//!
//! Spans are byte ranges into the line, always on char boundaries (every
//! delimiter is ASCII and runs of non-ASCII bytes are never split).

/// What a span of code is, for its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenKind {
    Keyword,
    Type,
    Function,
    String,
    Number,
    Comment,
    /// `true`, `null`, `ALL_CAPS` names, CSS value words.
    Constant,
    /// Object keys, attributes, variables, CSS properties.
    Property,
    /// HTML tags and CSS element selectors.
    Tag,
}

impl TokenKind {
    pub const ALL: [TokenKind; 9] = [
        TokenKind::Keyword,
        TokenKind::Type,
        TokenKind::Function,
        TokenKind::String,
        TokenKind::Number,
        TokenKind::Comment,
        TokenKind::Constant,
        TokenKind::Property,
        TokenKind::Tag,
    ];

    /// Position in [`TokenKind::ALL`], for colour tables.
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Short CSS class name for HTML export (`hl-kw`, ...).
    pub const fn css_class(self) -> &'static str {
        match self {
            TokenKind::Keyword => "hl-kw",
            TokenKind::Type => "hl-ty",
            TokenKind::Function => "hl-fn",
            TokenKind::String => "hl-str",
            TokenKind::Number => "hl-num",
            TokenKind::Comment => "hl-com",
            TokenKind::Constant => "hl-con",
            TokenKind::Property => "hl-prop",
            TokenKind::Tag => "hl-tag",
        }
    }
}

/// One coloured run, as a byte range into the line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    pub kind: TokenKind,
}

/// Languages with a lexer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lang {
    Rust,
    Python,
    JavaScript,
    TypeScript,
    Json,
    Html,
    Css,
    Bash,
    C,
    Cpp,
    Java,
    Go,
    Sql,
    Yaml,
    Markdown,
}

impl Lang {
    /// The language named by a fence info string such as `rust`,
    /// `py title="x"` or `rust,ignore`. Unknown names give `None`, and the
    /// block stays plain.
    pub fn from_fence_info(info: &str) -> Option<Lang> {
        let word = info
            .trim()
            .trim_start_matches('{')
            .trim_start_matches('.')
            .split(|c: char| c.is_whitespace() || c == ',' || c == '{' || c == '}')
            .next()?;
        if word.is_empty() || word.len() > 16 {
            return None;
        }
        let mut buf = [0u8; 16];
        for (dst, src) in buf.iter_mut().zip(word.bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        let lower = std::str::from_utf8(&buf[..word.len()]).ok()?;
        Some(match lower {
            "rust" | "rs" => Lang::Rust,
            "python" | "py" | "python3" | "py3" | "gyp" => Lang::Python,
            "javascript" | "js" | "jsx" | "mjs" | "cjs" | "node" => Lang::JavaScript,
            "typescript" | "ts" | "tsx" | "mts" | "cts" => Lang::TypeScript,
            "json" | "jsonc" | "json5" | "geojson" => Lang::Json,
            "html" | "htm" | "xhtml" | "xml" | "svg" | "vue" => Lang::Html,
            "css" | "scss" | "less" => Lang::Css,
            "bash" | "sh" | "shell" | "zsh" | "ksh" | "shellscript" => Lang::Bash,
            "c" | "h" => Lang::C,
            "cpp" | "c++" | "cc" | "cxx" | "hpp" | "hxx" | "h++" => Lang::Cpp,
            "java" => Lang::Java,
            "go" | "golang" => Lang::Go,
            "sql" | "mysql" | "postgres" | "postgresql" | "psql" | "sqlite" | "plsql" => Lang::Sql,
            "yaml" | "yml" => Lang::Yaml,
            "markdown" | "md" | "mdx" => Lang::Markdown,
            _ => return None,
        })
    }
}

const M_NORMAL: u8 = 0;
const M_BLOCK_COMMENT: u8 = 1;
const M_STR_DQ: u8 = 2;
const M_STR_SQ: u8 = 3;
const M_TRIPLE_DQ: u8 = 4;
const M_TRIPLE_SQ: u8 = 5;
const M_TEMPLATE: u8 = 6;
const M_RAW: u8 = 7;
const M_RAW_BACKTICK: u8 = 8;
const M_HTML_TAG: u8 = 9;
/// Inside a Bash here-document: `depth` is 1 for `<<-` (leading tabs
/// before the end marker are allowed), and `tag` is the marker's
/// [`heredoc_tag`].
const M_HEREDOC: u8 = 10;

/// Lexer state carried from the end of one line to the start of the next.
/// Four bytes, `Copy`: what is still open, a depth (nested comments,
/// raw-string hashes or CSS brace depth) and, in a Bash here-document, its
/// end marker's hash.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LineState {
    mode: u8,
    depth: u8,
    tag: u16,
}

impl LineState {
    pub const START: LineState = LineState {
        mode: M_NORMAL,
        depth: 0,
        tag: 0,
    };

    const fn new(mode: u8, depth: u8) -> Self {
        LineState {
            mode,
            depth,
            tag: 0,
        }
    }

    const fn heredoc(strip_tabs: bool, tag: u16) -> Self {
        LineState {
            mode: M_HEREDOC,
            depth: strip_tabs as u8,
            tag,
        }
    }
}

/// A 16-bit hash of a here-document's end marker: the state can't hold the
/// marker itself, and a line that only matches the hash by chance is one in
/// 65,536.
fn heredoc_tag(marker: &[u8]) -> u16 {
    let mut h: u32 = 0x811c_9dc5;
    for &c in marker {
        h = (h ^ u32::from(c)).wrapping_mul(0x0100_0193);
    }
    (h ^ (h >> 16)) as u16
}

/// Whether `line` ends the here-document of `state`: it holds just the end
/// marker (after leading tabs, for `<<-`).
fn heredoc_ends(line: &[u8], state: LineState) -> bool {
    let mut l = line;
    if state.depth == 1 {
        while let [b'\t', rest @ ..] = l {
            l = rest;
        }
    }
    if let [rest @ .., b'\r'] = l {
        l = rest;
    }
    !l.is_empty() && heredoc_tag(l) == state.tag
}

/// Most bytes of one line that are coloured, in the editor and in the
/// exports alike: the rest of a longer line is drawn plain, and the state
/// after the cap is carried to the next line, so all of them colour the
/// lines after it the same way.
pub const LINE_COLOR_MAX: usize = 16 * 1024;

/// The part of `line` that is coloured: all of it, or its first
/// [`LINE_COLOR_MAX`] bytes.
pub fn colored_part(line: &str) -> &str {
    if line.len() <= LINE_COLOR_MAX {
        line
    } else {
        &line[..crate::model::text_ops::floor_char_boundary(line, LINE_COLOR_MAX)]
    }
}

/// Colour one line of `lang` code that starts in `state`. Appends spans to
/// `out` (which is not cleared) and returns the state for the next line.
pub fn highlight_line(lang: Lang, state: LineState, line: &str, out: &mut Vec<Span>) -> LineState {
    let mut lx = Lexer {
        b: line.as_bytes(),
        i: 0,
        out: Some(out),
        regex_failed_once: false,
        regex_dead: Vec::new(),
    };
    lx.run(lang, state)
}

/// The state after one line, without collecting spans (for catching up on
/// lines that are not drawn).
pub fn line_end_state(lang: Lang, state: LineState, line: &str) -> LineState {
    if matches!(lang, Lang::Yaml | Lang::Markdown) {
        return LineState::START;
    }
    // Only a line that can open or close something multi-line can change the
    // state, and most lines in most languages hold none of these bytes.
    if state == LineState::START && !may_change_state(lang, line.as_bytes()) {
        return state;
    }
    let mut lx = Lexer {
        b: line.as_bytes(),
        i: 0,
        out: None,
        regex_failed_once: false,
        regex_dead: Vec::new(),
    };
    lx.run_end_state(lang, state)
}

fn may_change_state(lang: Lang, b: &[u8]) -> bool {
    match lang {
        Lang::Yaml | Lang::Markdown => false,
        Lang::Json => memchr::memchr(b'/', b).is_some(),
        Lang::Html => memchr::memchr(b'<', b).is_some(),
        Lang::Css => memchr::memchr3(b'/', b'{', b'}', b).is_some(),
        Lang::Bash => memchr::memchr3(b'"', b'\'', b'<', b).is_some(),
        Lang::Python => memchr::memchr2(b'"', b'\'', b).is_some(),
        Lang::JavaScript | Lang::TypeScript => memchr::memchr2(b'/', b'`', b).is_some(),
        Lang::Go => memchr::memchr2(b'/', b'`', b).is_some(),
        Lang::Rust => memchr::memchr2(b'/', b'"', b).is_some(),
        Lang::Java => memchr::memchr2(b'/', b'"', b).is_some(),
        Lang::C | Lang::Cpp | Lang::Sql => memchr::memchr(b'/', b).is_some(),
    }
}
const RUST_KW: &[&str] = &[
    "Self", "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
    "extern", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "static", "struct", "super", "trait", "type", "union", "unsafe",
    "use", "where", "while", "yield",
];
const RUST_TY: &[&str] = &[
    "bool", "char", "f32", "f64", "i128", "i16", "i32", "i64", "i8", "isize", "str", "u128", "u16",
    "u32", "u64", "u8", "usize",
];
const RUST_CONST: &[&str] = &["Err", "None", "Ok", "Some", "false", "true"];
const PY_KW: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "case", "class", "continue", "def", "del",
    "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is",
    "lambda", "match", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with",
    "yield",
];
const PY_TY: &[&str] = &[
    "bool",
    "bytes",
    "dict",
    "float",
    "frozenset",
    "int",
    "list",
    "object",
    "set",
    "str",
    "tuple",
    "type",
];
const PY_CONST: &[&str] = &["False", "None", "True", "cls", "self"];
const JS_KW: &[&str] = &[
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "export",
    "extends",
    "finally",
    "for",
    "from",
    "function",
    "get",
    "if",
    "import",
    "in",
    "instanceof",
    "let",
    "new",
    "of",
    "return",
    "set",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
];
const JS_CONST: &[&str] = &["Infinity", "NaN", "false", "null", "true", "undefined"];
const TS_KW: &[&str] = &[
    "abstract",
    "as",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "declare",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "finally",
    "for",
    "from",
    "function",
    "get",
    "if",
    "implements",
    "import",
    "in",
    "infer",
    "instanceof",
    "interface",
    "is",
    "keyof",
    "let",
    "namespace",
    "new",
    "of",
    "private",
    "protected",
    "public",
    "readonly",
    "return",
    "satisfies",
    "set",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "try",
    "type",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
];
const TS_TY: &[&str] = &[
    "any", "bigint", "boolean", "never", "number", "object", "string", "symbol", "unknown", "void",
];
const C_KW: &[&str] = &[
    "auto", "break", "case", "const", "continue", "default", "do", "else", "enum", "extern", "for",
    "goto", "if", "inline", "register", "restrict", "return", "sizeof", "static", "struct",
    "switch", "typedef", "union", "volatile", "while",
];
const C_TY: &[&str] = &[
    "FILE", "bool", "char", "double", "float", "int", "int16_t", "int32_t", "int64_t", "int8_t",
    "long", "short", "signed", "size_t", "uint16_t", "uint32_t", "uint64_t", "uint8_t", "unsigned",
    "void",
];
const C_CONST: &[&str] = &["NULL", "false", "true"];
const CPP_KW: &[&str] = &[
    "alignas",
    "alignof",
    "and",
    "auto",
    "break",
    "case",
    "catch",
    "class",
    "co_await",
    "co_return",
    "co_yield",
    "const",
    "const_cast",
    "consteval",
    "constexpr",
    "continue",
    "decltype",
    "default",
    "delete",
    "do",
    "dynamic_cast",
    "else",
    "enum",
    "explicit",
    "export",
    "extern",
    "for",
    "friend",
    "goto",
    "if",
    "inline",
    "mutable",
    "namespace",
    "new",
    "noexcept",
    "not",
    "operator",
    "or",
    "private",
    "protected",
    "public",
    "register",
    "reinterpret_cast",
    "requires",
    "return",
    "sizeof",
    "static",
    "static_assert",
    "static_cast",
    "struct",
    "switch",
    "template",
    "this",
    "throw",
    "try",
    "typedef",
    "typeid",
    "typename",
    "union",
    "using",
    "virtual",
    "volatile",
    "while",
];
const CPP_TY: &[&str] = &[
    "array",
    "bool",
    "char",
    "char16_t",
    "char32_t",
    "double",
    "float",
    "int",
    "int16_t",
    "int32_t",
    "int64_t",
    "int8_t",
    "long",
    "map",
    "optional",
    "pair",
    "set",
    "shared_ptr",
    "short",
    "signed",
    "size_t",
    "string",
    "uint16_t",
    "uint32_t",
    "uint64_t",
    "uint8_t",
    "unique_ptr",
    "unordered_map",
    "unsigned",
    "vector",
    "void",
    "wchar_t",
];
const CPP_CONST: &[&str] = &["NULL", "false", "nullptr", "std", "true"];
const JAVA_KW: &[&str] = &[
    "abstract",
    "assert",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "default",
    "do",
    "else",
    "enum",
    "extends",
    "final",
    "finally",
    "for",
    "goto",
    "if",
    "implements",
    "import",
    "instanceof",
    "interface",
    "native",
    "new",
    "package",
    "permits",
    "private",
    "protected",
    "public",
    "record",
    "return",
    "sealed",
    "static",
    "strictfp",
    "super",
    "switch",
    "synchronized",
    "this",
    "throw",
    "throws",
    "transient",
    "try",
    "var",
    "volatile",
    "while",
    "yield",
];
const JAVA_TY: &[&str] = &[
    "boolean", "byte", "char", "double", "float", "int", "long", "short", "void",
];
const JAVA_CONST: &[&str] = &["false", "null", "true"];
const GO_KW: &[&str] = &[
    "break",
    "case",
    "chan",
    "const",
    "continue",
    "default",
    "defer",
    "else",
    "fallthrough",
    "for",
    "func",
    "go",
    "goto",
    "if",
    "import",
    "interface",
    "map",
    "package",
    "range",
    "return",
    "select",
    "struct",
    "switch",
    "type",
    "var",
];
const GO_TY: &[&str] = &[
    "any",
    "bool",
    "byte",
    "complex128",
    "complex64",
    "error",
    "float32",
    "float64",
    "int",
    "int16",
    "int32",
    "int64",
    "int8",
    "rune",
    "string",
    "uint",
    "uint16",
    "uint32",
    "uint64",
    "uint8",
    "uintptr",
];
const GO_CONST: &[&str] = &["false", "iota", "nil", "true"];
const SQL_KW: &[&str] = &[
    "add",
    "all",
    "alter",
    "and",
    "as",
    "asc",
    "begin",
    "between",
    "by",
    "case",
    "check",
    "column",
    "commit",
    "constraint",
    "create",
    "cross",
    "database",
    "default",
    "delete",
    "desc",
    "distinct",
    "drop",
    "else",
    "end",
    "exists",
    "foreign",
    "from",
    "full",
    "group",
    "having",
    "if",
    "in",
    "index",
    "inner",
    "insert",
    "into",
    "is",
    "join",
    "key",
    "left",
    "like",
    "limit",
    "not",
    "null",
    "offset",
    "on",
    "or",
    "order",
    "outer",
    "primary",
    "references",
    "returning",
    "right",
    "rollback",
    "select",
    "set",
    "table",
    "then",
    "transaction",
    "union",
    "unique",
    "update",
    "using",
    "values",
    "view",
    "when",
    "where",
    "with",
];
const SQL_TY: &[&str] = &[
    "bigint",
    "bit",
    "blob",
    "boolean",
    "char",
    "date",
    "datetime",
    "decimal",
    "double",
    "float",
    "int",
    "integer",
    "json",
    "numeric",
    "real",
    "serial",
    "smallint",
    "text",
    "time",
    "timestamp",
    "uuid",
    "varchar",
];
const SQL_CONST: &[&str] = &["false", "true"];
const SH_KW: &[&str] = &[
    "case", "do", "done", "elif", "else", "esac", "fi", "for", "function", "if", "in", "select",
    "then", "until", "while",
];
const SH_BUILTIN: &[&str] = &[
    "alias", "break", "cd", "continue", "declare", "echo", "eval", "exec", "exit", "export",
    "local", "printf", "read", "readonly", "return", "set", "shift", "source", "test", "trap",
    "unset",
];
const JSON_CONST: &[&str] = &["false", "null", "true"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum SingleQuote {
    /// `'` is not special (Go runes, C chars are handled like `Char`).
    Plain,
    /// `'x'` is a char literal; in Rust a lone `'a` is a lifetime.
    Char,
    /// `'...'` is a string on one line.
    String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Backtick {
    None,
    /// JavaScript template literal, may span lines.
    Template,
    /// Go raw string, may span lines.
    Raw,
}

struct Spec {
    line_comments: &'static [&'static str],
    block_comment: Option<(&'static str, &'static str)>,
    nested_comments: bool,
    keywords: &'static [&'static str],
    types: &'static [&'static str],
    constants: &'static [&'static str],
    /// Keywords after which the next name is a function name.
    fn_intro: &'static [&'static str],
    /// Keywords after which the next name is a type name.
    type_intro: &'static [&'static str],
    caps_are_types: bool,
    dq_multiline: bool,
    single_quote: SingleQuote,
    backtick: Backtick,
    /// Python `"""` / `'''`, Java text blocks.
    triple_quotes: bool,
    /// Rust: `r#"..."#`, `b"..."`, lifetimes, `#[attr]`, `name!(...)`.
    rust: bool,
    /// Python string prefixes `f"`, `rb"` ...
    py_prefixes: bool,
    /// `@decorator` / `@Annotation`.
    at_names: bool,
    /// C preprocessor lines.
    preprocessor: bool,
    /// `$` inside names (JavaScript).
    dollar_names: bool,
    /// Keywords match in any case (SQL); lists are lowercase.
    case_insensitive: bool,
    /// A string followed by `:` is a key (JSON).
    string_keys: bool,
    /// `/re/flags` regular expression literals (JavaScript).
    regex_literals: bool,
}

const fn spec() -> Spec {
    Spec {
        line_comments: &[],
        block_comment: None,
        nested_comments: false,
        keywords: &[],
        types: &[],
        constants: &[],
        fn_intro: &[],
        type_intro: &[],
        caps_are_types: false,
        dq_multiline: false,
        single_quote: SingleQuote::Plain,
        backtick: Backtick::None,
        triple_quotes: false,
        rust: false,
        py_prefixes: false,
        at_names: false,
        preprocessor: false,
        dollar_names: false,
        case_insensitive: false,
        string_keys: false,
        regex_literals: false,
    }
}

const C_LIKE_COMMENTS: Option<(&str, &str)> = Some(("/*", "*/"));

static RUST: Spec = Spec {
    line_comments: &["//"],
    block_comment: C_LIKE_COMMENTS,
    nested_comments: true,
    keywords: RUST_KW,
    types: RUST_TY,
    constants: RUST_CONST,
    fn_intro: &["fn"],
    type_intro: &["enum", "impl", "struct", "trait", "type", "union"],
    caps_are_types: true,
    dq_multiline: true,
    single_quote: SingleQuote::Char,
    rust: true,
    ..spec()
};

static PYTHON: Spec = Spec {
    line_comments: &["#"],
    keywords: PY_KW,
    types: PY_TY,
    constants: PY_CONST,
    fn_intro: &["def"],
    type_intro: &["class"],
    caps_are_types: true,
    single_quote: SingleQuote::String,
    triple_quotes: true,
    py_prefixes: true,
    at_names: true,
    ..spec()
};

static JAVASCRIPT: Spec = Spec {
    line_comments: &["//"],
    block_comment: C_LIKE_COMMENTS,
    keywords: JS_KW,
    constants: JS_CONST,
    fn_intro: &["function"],
    type_intro: &["class", "extends", "new"],
    caps_are_types: true,
    single_quote: SingleQuote::String,
    backtick: Backtick::Template,
    at_names: true,
    dollar_names: true,
    regex_literals: true,
    ..spec()
};

static TYPESCRIPT: Spec = Spec {
    keywords: TS_KW,
    types: TS_TY,
    type_intro: &[
        "class",
        "enum",
        "extends",
        "implements",
        "interface",
        "new",
        "type",
    ],
    ..JAVASCRIPT
};

static JSON: Spec = Spec {
    line_comments: &["//"],
    block_comment: C_LIKE_COMMENTS,
    constants: JSON_CONST,
    string_keys: true,
    ..spec()
};

static C: Spec = Spec {
    line_comments: &["//"],
    block_comment: C_LIKE_COMMENTS,
    keywords: C_KW,
    types: C_TY,
    constants: C_CONST,
    type_intro: &["enum", "struct", "union"],
    single_quote: SingleQuote::Char,
    preprocessor: true,
    ..spec()
};

static CPP: Spec = Spec {
    keywords: CPP_KW,
    types: CPP_TY,
    constants: CPP_CONST,
    type_intro: &["class", "enum", "struct", "typename", "union"],
    caps_are_types: true,
    ..C
};

static JAVA: Spec = Spec {
    line_comments: &["//"],
    block_comment: C_LIKE_COMMENTS,
    keywords: JAVA_KW,
    types: JAVA_TY,
    constants: JAVA_CONST,
    type_intro: &[
        "class",
        "enum",
        "extends",
        "implements",
        "interface",
        "new",
        "record",
    ],
    caps_are_types: true,
    single_quote: SingleQuote::Char,
    triple_quotes: true,
    at_names: true,
    ..spec()
};

static GO: Spec = Spec {
    line_comments: &["//"],
    block_comment: C_LIKE_COMMENTS,
    keywords: GO_KW,
    types: GO_TY,
    constants: GO_CONST,
    fn_intro: &["func"],
    type_intro: &["type"],
    caps_are_types: true,
    single_quote: SingleQuote::Char,
    backtick: Backtick::Raw,
    ..spec()
};

static SQL: Spec = Spec {
    line_comments: &["--"],
    block_comment: C_LIKE_COMMENTS,
    keywords: SQL_KW,
    types: SQL_TY,
    constants: SQL_CONST,
    single_quote: SingleQuote::String,
    case_insensitive: true,
    ..spec()
};

struct Lexer<'a, 'o> {
    b: &'a [u8],
    i: usize,
    /// `None` when only the end state is wanted.
    out: Option<&'o mut Vec<Span>>,
    /// True after one unclosed `/` on this line; a second failure allocates
    /// `regex_dead` so pathological `/[/[/[` lines stay O(N).
    regex_failed_once: bool,
    regex_dead: Vec<u64>,
}

#[inline]
fn is_name_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c >= 0x80
}

#[inline]
fn is_name_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

#[inline]
fn is_space(c: u8) -> bool {
    c == b' ' || c == b'\t' || c == b'\r'
}

fn in_list(list: &[&str], word: &str) -> bool {
    list.binary_search(&word).is_ok()
}

/// `word` lowercased into `buf`, or `None` if it is too long or not ASCII.
fn ascii_lower<'b>(word: &str, buf: &'b mut [u8; 24]) -> Option<&'b str> {
    if word.len() > buf.len() || !word.is_ascii() {
        return None;
    }
    for (dst, src) in buf.iter_mut().zip(word.bytes()) {
        *dst = src.to_ascii_lowercase();
    }
    std::str::from_utf8(&buf[..word.len()]).ok()
}

fn is_all_caps(word: &str) -> bool {
    word.len() >= 2
        && word.bytes().any(|c| c.is_ascii_uppercase())
        && word
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
}

/// Whether `b[..pos]` (starting no earlier than `floor`) ends with a standalone
/// Rust raw-string prefix (`r`, `br`, or `cr`).
#[inline]
fn is_rust_raw_prefix(b: &[u8], floor: usize, pos: usize) -> bool {
    if pos <= floor || b[pos - 1] != b'r' {
        return false;
    }
    let prefix_start = if pos >= floor + 2 && matches!(b[pos - 2], b'b' | b'c') {
        pos - 2
    } else {
        pos - 1
    };
    prefix_start == floor || !is_name_char(b[prefix_start - 1])
}

/// Words after which a JavaScript `/` starts a regular expression rather
/// than dividing.
const JS_REGEX_AFTER: &[&str] = &[
    "await",
    "case",
    "delete",
    "do",
    "else",
    "in",
    "instanceof",
    "new",
    "of",
    "return",
    "throw",
    "typeof",
    "void",
    "yield",
];

/// Whether a JavaScript `/` at `i` may start a regular expression, judged
/// from the bytes before it alone (so the full lexer and the end-state
/// scanner judge it the same way): at the start of the line, after an
/// operator or opening bracket, or after a word like `return`; not after a
/// name, a number, a closing bracket or a string, where it divides.
fn js_regex_may_start(b: &[u8], i: usize) -> bool {
    let mut j = i;
    while j > 0 && is_space(b[j - 1]) {
        j -= 1;
    }
    let Some(&prev) = j.checked_sub(1).and_then(|p| b.get(p)) else {
        // First on the line: `/ b` continues a division from the line
        // before (a regex rarely starts with a space), while `/re/` is a
        // regex.
        return !b.get(i + 1).copied().is_some_and(is_space);
    };
    if is_name_char(prev) || prev == b'$' {
        let mut start = j;
        while start > 0 && (is_name_char(b[start - 1]) || b[start - 1] == b'$') {
            start -= 1;
        }
        return std::str::from_utf8(&b[start..j]).is_ok_and(|word| in_list(JS_REGEX_AFTER, word));
    }
    !matches!(prev, b')' | b']' | b'"' | b'\'' | b'`' | b'.')
}

impl Lexer<'_, '_> {
    #[inline]
    fn peek(&self, ahead: usize) -> Option<u8> {
        self.b.get(self.i + ahead).copied()
    }

    #[inline]
    fn at(&self, pat: &str) -> bool {
        self.b[self.i..].starts_with(pat.as_bytes())
    }

    #[inline]
    fn emit(&mut self, start: usize, end: usize, kind: TokenKind) {
        if end <= start {
            return;
        }
        if let Some(out) = self.out.as_deref_mut() {
            if let Some(last) = out.last_mut() {
                if last.kind == kind && last.end as usize == start {
                    last.end = end as u32;
                    return;
                }
            }
            out.push(Span {
                start: start as u32,
                end: end as u32,
                kind,
            });
        }
    }

    /// At a `/`: skip a regular expression literal (`/a[/]b\/c/gi`) that
    /// ends on this line and return `true`, else stay put and return
    /// `false`.
    fn regex_literal(&mut self) -> bool {
        let mut j = self.i + 1;
        let mut in_class = false;
        let use_dead = !self.regex_dead.is_empty();
        let mut failed = false;
        loop {
            if use_dead && j < self.b.len() {
                let bit = (j << 1) | usize::from(in_class);
                if (self.regex_dead[bit >> 6] & (1u64 << (bit & 63))) != 0 {
                    failed = true;
                    break;
                }
            }
            match self.b.get(j) {
                None => {
                    failed = true;
                    break;
                }
                Some(b'\\') => j += 2,
                Some(b'[') => {
                    in_class = true;
                    j += 1;
                }
                Some(b']') => {
                    in_class = false;
                    j += 1;
                }
                Some(b'/') if !in_class => break,
                Some(_) => j += 1,
            }
        }
        if failed {
            if !self.regex_failed_once {
                self.regex_failed_once = true;
                return false;
            }
            if self.regex_dead.is_empty() {
                self.regex_dead.resize((self.b.len() * 2).div_ceil(64), 0);
            }
            let mut k = self.i + 1;
            let mut cls = false;
            while let Some(&byte) = self.b.get(k) {
                let bit = (k << 1) | usize::from(cls);
                let word = &mut self.regex_dead[bit >> 6];
                let mask = 1u64 << (bit & 63);
                if (*word & mask) != 0 {
                    break;
                }
                *word |= mask;
                match byte {
                    b'\\' => k += 2,
                    b'[' => {
                        cls = true;
                        k += 1;
                    }
                    b']' => {
                        cls = false;
                        k += 1;
                    }
                    _ => k += 1,
                }
            }
            return false;
        }
        j += 1;
        while self.b.get(j).is_some_and(u8::is_ascii_alphabetic) {
            j += 1;
        }
        self.i = j;
        true
    }

    /// Advance past the next run of at least `ticks` consecutive backticks
    /// (matching `until("`".repeat(ticks), false)` without allocating).
    fn until_backticks(&mut self, ticks: usize) -> bool {
        let mut pos = self.i;
        while let Some(rel) = memchr::memchr(b'`', &self.b[pos..]) {
            let at = pos + rel;
            let mut end = at + 1;
            while end < self.b.len() && self.b[end] == b'`' && end - at < ticks {
                end += 1;
            }
            if end - at == ticks {
                self.i = end;
                return true;
            }
            pos = end;
        }
        false
    }

    fn skip_space(&mut self) {
        while self.i < self.b.len() && is_space(self.b[self.i]) {
            self.i += 1;
        }
    }

    fn take_name(&mut self, dollar: bool) -> usize {
        let start = self.i;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if is_name_char(c) || (dollar && c == b'$') {
                self.i += 1;
            } else {
                break;
            }
        }
        start
    }

    /// Skip past a char that is not part of a token. Non-ASCII runs are
    /// skipped whole so spans stay on char boundaries.
    fn skip_other(&mut self) {
        self.i += 1;
        while self.i < self.b.len() && (self.b[self.i] & 0xC0) == 0x80 {
            self.i += 1;
        }
    }

    fn number(&mut self) {
        let start = self.i;
        let hex = self.b[self.i] == b'0' && matches!(self.peek(1), Some(b'x' | b'X'));
        self.i += 1;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            let digit_dot = c == b'.' && self.peek(1).is_some_and(|d| d.is_ascii_digit());
            let exponent_sign = (c == b'+' || c == b'-')
                && !hex
                && matches!(self.b[self.i - 1], b'e' | b'E')
                && self.peek(1).is_some_and(|d| d.is_ascii_digit());
            if c.is_ascii_alphanumeric() || c == b'_' || digit_dot || exponent_sign {
                self.i += 1;
            } else {
                break;
            }
        }
        self.emit(start, self.i, TokenKind::Number);
    }

    /// Scan a quoted string body from `self.i` up to and including `quote`.
    /// Returns whether it closed on this line.
    fn quoted(&mut self, quote: u8, escapes: bool) -> bool {
        if !escapes {
            return match memchr::memchr(quote, &self.b[self.i..]) {
                Some(p) => {
                    self.i += p + 1;
                    true
                }
                None => {
                    self.i = self.b.len();
                    false
                }
            };
        }
        while self.i < self.b.len() {
            match memchr::memchr2(quote, b'\\', &self.b[self.i..]) {
                Some(p) => {
                    self.i += p;
                    if self.b[self.i] == b'\\' {
                        self.i = (self.i + 2).min(self.b.len());
                    } else {
                        self.i += 1;
                        return true;
                    }
                }
                None => {
                    self.i = self.b.len();
                    return false;
                }
            }
        }
        false
    }

    /// Scan to the end of `close` (a multi-byte closer), honouring
    /// backslash escapes when asked. Returns whether it closed.
    fn until(&mut self, close: &str, escapes: bool) -> bool {
        let close = close.as_bytes();
        let Some(&first) = close.first() else {
            return true;
        };
        while self.i < self.b.len() {
            let found = if escapes {
                memchr::memchr2(first, b'\\', &self.b[self.i..])
            } else {
                memchr::memchr(first, &self.b[self.i..])
            };
            let Some(p) = found else {
                self.i = self.b.len();
                return false;
            };
            self.i += p;
            if escapes && self.b[self.i] == b'\\' {
                self.i = (self.i + 2).min(self.b.len());
                continue;
            }
            if self.b[self.i..].starts_with(close) {
                self.i += close.len();
                return true;
            }
            self.i += 1;
        }
        false
    }

    /// Block comment body; `depth` counts open comments when they nest.
    /// Returns the depth still open at the end of the line (0 = closed).
    fn block_comment(
        &mut self,
        from: usize,
        open: &str,
        close: &str,
        nested: bool,
        mut depth: u8,
    ) -> u8 {
        let close_b = close.as_bytes();
        let open_b = open.as_bytes();
        let c0 = close_b[0];
        let o0 = open_b[0];
        while self.i < self.b.len() {
            let found = if nested {
                memchr::memchr2(c0, o0, &self.b[self.i..])
            } else {
                memchr::memchr(c0, &self.b[self.i..])
            };
            let Some(p) = found else {
                self.i = self.b.len();
                break;
            };
            self.i += p;
            if self.b[self.i..].starts_with(close_b) {
                self.i += close_b.len();
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break;
                }
            } else if nested && self.b[self.i..].starts_with(open_b) {
                self.i += open_b.len();
                depth = depth.saturating_add(1);
            } else {
                self.i += 1;
            }
        }
        self.emit(from, self.i, TokenKind::Comment);
        depth
    }

    /// A Rust `#[...]` / `#![...]` attribute from its `#`, up to and
    /// including the `]` that balances the first `[`. Brackets inside string
    /// literals (`#[doc = "see [Vec]"]`) and nested brackets don't end it.
    /// Runs to the end of the line when it doesn't close.
    fn attribute(&mut self) {
        let n = self.b.len();
        let mut depth = 0usize;
        while self.i < n {
            let c = self.b[self.i];
            match c {
                b'[' => {
                    depth += 1;
                    self.i += 1;
                }
                b']' => {
                    self.i += 1;
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return;
                    }
                }
                b'"' => {
                    self.i += 1;
                    self.quoted(b'"', true);
                }
                b'r' if self.i == 0 || !is_name_char(self.b[self.i - 1]) => {
                    let hashes = self.b[self.i + 1..]
                        .iter()
                        .take_while(|&&h| h == b'#')
                        .count();
                    if self.b.get(self.i + 1 + hashes) == Some(&b'"') && hashes <= u8::MAX as usize
                    {
                        self.i += 1 + hashes + 1;
                        self.raw_string(hashes as u8);
                    } else {
                        self.i += 1;
                    }
                }
                _ => self.skip_other(),
            }
        }
    }

    /// Rust raw string body after the opening quote; `hashes` is the number
    /// of `#`. Returns whether it closed.
    fn raw_string(&mut self, hashes: u8) -> bool {
        let n = hashes as usize;
        while self.i < self.b.len() {
            let Some(p) = memchr::memchr(b'"', &self.b[self.i..]) else {
                self.i = self.b.len();
                return false;
            };
            self.i += p;
            let tail = &self.b[self.i + 1..];
            if tail.len() >= n && tail[..n].iter().all(|&c| c == b'#') {
                self.i += 1 + n;
                return true;
            }
            self.i += 1;
        }
        false
    }

    fn run(&mut self, lang: Lang, state: LineState) -> LineState {
        match lang {
            Lang::Rust => self.generic(&RUST, state),
            Lang::Python => self.generic(&PYTHON, state),
            Lang::JavaScript => self.generic(&JAVASCRIPT, state),
            Lang::TypeScript => self.generic(&TYPESCRIPT, state),
            Lang::Json => self.generic(&JSON, state),
            Lang::C => self.generic(&C, state),
            Lang::Cpp => self.generic(&CPP, state),
            Lang::Java => self.generic(&JAVA, state),
            Lang::Go => self.generic(&GO, state),
            Lang::Sql => self.generic(&SQL, state),
            Lang::Bash => self.bash(state),
            Lang::Html => self.html(state),
            Lang::Css => self.css(state),
            Lang::Yaml => self.yaml(),
            Lang::Markdown => self.markdown(),
        }
    }

    /// Fast state-only scanner for [`line_end_state`]. Must agree identically
    /// with [`Self::run`] on the returned [`LineState`] for every input.
    fn run_end_state(&mut self, lang: Lang, state: LineState) -> LineState {
        match lang {
            Lang::Rust => self.generic_end_state(lang, &RUST, state),
            Lang::Python => self.generic_end_state(lang, &PYTHON, state),
            Lang::JavaScript => self.generic_end_state(lang, &JAVASCRIPT, state),
            Lang::TypeScript => self.generic_end_state(lang, &TYPESCRIPT, state),
            Lang::Json => self.generic_end_state(lang, &JSON, state),
            Lang::C => self.generic_end_state(lang, &C, state),
            Lang::Cpp => self.generic_end_state(lang, &CPP, state),
            Lang::Java => self.generic_end_state(lang, &JAVA, state),
            Lang::Go => self.generic_end_state(lang, &GO, state),
            Lang::Sql => self.generic_end_state(lang, &SQL, state),
            Lang::Bash => self.bash_end_state(state),
            Lang::Html => self.html_end_state(state),
            Lang::Css => self.css_end_state(state),
            Lang::Yaml | Lang::Markdown => LineState::START,
        }
    }

    fn generic_end_state(&mut self, lang: Lang, spec: &Spec, state: LineState) -> LineState {
        if let Some(open) = self.resume(spec, state) {
            return open;
        }
        if spec.preprocessor {
            self.skip_space();
            if self.peek(0) == Some(b'#') {
                return LineState::START;
            }
        }
        if !may_change_state(lang, &self.b[self.i..]) {
            return LineState::START;
        }
        // Choose up to 3 primary trigger bytes plus 1 optional 4th trigger byte
        // checked once per line so common lines run a single SIMD `memchr3`.
        let (b1, b2, b3, extra) = match lang {
            Lang::Json => (b'/', b'"', b'/', None),
            Lang::Python => (b'#', b'"', b'\'', None),
            Lang::C | Lang::Cpp | Lang::Java => (b'/', b'"', b'\'', None),
            Lang::Rust => (b'/', b'"', b'\'', Some(b'#')),
            Lang::JavaScript | Lang::TypeScript | Lang::Go => (b'/', b'"', b'\'', Some(b'`')),
            Lang::Sql => (b'/', b'"', b'\'', Some(b'-')),
            _ => unreachable!(),
        };
        let b4 = extra.filter(|&b| memchr::memchr(b, &self.b[self.i..]).is_some());
        let n = self.b.len();
        // Lowest byte index that can still belong to an unconsumed identifier
        // (prevents a consumed Rust lifetime `'r` from pairing with `"`/`#`).
        let mut token_floor = self.i;

        while self.i < n {
            let tail = &self.b[self.i..];
            let found = if b3 == b1 {
                memchr::memchr2(b1, b2, tail)
            } else if let Some(b4) = b4 {
                match memchr::memchr3(b1, b2, b3, tail) {
                    Some(a) => Some(memchr::memchr(b4, &tail[..a]).unwrap_or(a)),
                    None => memchr::memchr(b4, tail),
                }
            } else {
                memchr::memchr3(b1, b2, b3, tail)
            };
            let Some(p) = found else {
                break;
            };
            self.i += p;
            let c = self.b[self.i];
            match c {
                b'/' => {
                    if self.peek(1) == Some(b'/') && spec.line_comments.contains(&"//") {
                        return LineState::START;
                    }
                    if let Some((open, close)) = spec.block_comment {
                        if self.at(open) {
                            let start = self.i;
                            self.i += open.len();
                            let depth =
                                self.block_comment(start, open, close, spec.nested_comments, 1);
                            if depth > 0 {
                                return LineState::new(M_BLOCK_COMMENT, depth);
                            }
                            token_floor = self.i;
                            continue;
                        }
                    }
                    if spec.regex_literals
                        && js_regex_may_start(self.b, self.i)
                        && self.regex_literal()
                    {
                        token_floor = self.i;
                        continue;
                    }
                    self.i += 1;
                    token_floor = self.i;
                }
                b'-' => {
                    if self.peek(1) == Some(b'-') && spec.line_comments.contains(&"--") {
                        return LineState::START;
                    }
                    self.i += 1;
                    token_floor = self.i;
                }
                b'#' => {
                    if spec.line_comments.contains(&"#") {
                        return LineState::START;
                    }
                    if spec.rust {
                        let hash_pos = self.i;
                        if is_rust_raw_prefix(self.b, token_floor, hash_pos) {
                            let mut hashes = 0u8;
                            while self.peek(0) == Some(b'#') {
                                hashes = hashes.saturating_add(1);
                                self.i += 1;
                            }
                            if self.peek(0) == Some(b'"') {
                                self.i += 1;
                                if !self.raw_string(hashes) {
                                    return LineState::new(M_RAW, hashes);
                                }
                                token_floor = self.i;
                                continue;
                            }
                            self.i = hash_pos;
                        }
                        if matches!(
                            (self.peek(1), self.peek(2)),
                            (Some(b'['), _) | (Some(b'!'), Some(b'['))
                        ) {
                            self.attribute();
                            token_floor = self.i;
                            continue;
                        }
                    }
                    self.i += 1;
                    token_floor = self.i;
                }
                b'"' => {
                    if spec.rust && is_rust_raw_prefix(self.b, token_floor, self.i) {
                        self.i += 1;
                        if !self.raw_string(0) {
                            return LineState::new(M_RAW, 0);
                        }
                        token_floor = self.i;
                        continue;
                    }
                    if spec.triple_quotes && self.at("\"\"\"") {
                        self.i += 3;
                        if !self.until("\"\"\"", true) {
                            return LineState::new(M_TRIPLE_DQ, 0);
                        }
                        token_floor = self.i;
                        continue;
                    }
                    self.i += 1;
                    let closed = self.quoted(b'"', true);
                    if !closed && spec.dq_multiline {
                        return LineState::new(M_STR_DQ, 0);
                    }
                    token_floor = self.i;
                }
                b'\'' => {
                    if spec.triple_quotes
                        && spec.single_quote == SingleQuote::String
                        && self.at("'''")
                    {
                        self.i += 3;
                        if !self.until("'''", true) {
                            return LineState::new(M_TRIPLE_SQ, 0);
                        }
                        token_floor = self.i;
                        continue;
                    }
                    match spec.single_quote {
                        SingleQuote::String => {
                            self.i += 1;
                            self.quoted(b'\'', true);
                        }
                        SingleQuote::Char => {
                            if self.char_literal(spec.rust).is_none() {
                                self.i += 1;
                            }
                        }
                        SingleQuote::Plain => {
                            self.i += 1;
                        }
                    }
                    token_floor = self.i;
                }
                b'`' => {
                    match spec.backtick {
                        Backtick::Template | Backtick::Raw => {
                            let raw = spec.backtick == Backtick::Raw;
                            self.i += 1;
                            if !self.quoted(b'`', !raw) {
                                return LineState::new(
                                    if raw { M_RAW_BACKTICK } else { M_TEMPLATE },
                                    0,
                                );
                            }
                        }
                        Backtick::None => {
                            self.i += 1;
                        }
                    }
                    token_floor = self.i;
                }
                _ => {
                    self.i += 1;
                    token_floor = self.i;
                }
            }
        }
        LineState::START
    }

    fn bash_end_state(&mut self, state: LineState) -> LineState {
        if state.mode == M_HEREDOC {
            return if heredoc_ends(self.b, state) {
                LineState::START
            } else {
                state
            };
        }
        match state.mode {
            M_STR_DQ | M_STR_SQ => {
                let closed = if state.mode == M_STR_DQ {
                    self.quoted(b'"', true)
                } else {
                    self.quoted(b'\'', false)
                };
                if !closed {
                    return state;
                }
            }
            _ => {}
        }
        // A `<<` may open a here-document: take the full lexer.
        if memchr::memchr(b'<', &self.b[self.i..]).is_some() {
            return self.bash(LineState::START);
        }
        if memchr::memchr2(b'"', b'\'', &self.b[self.i..]).is_none() {
            return LineState::START;
        }
        // The full lexer lets an `-option` word run over `${` up to a quote,
        // and reads `$$` as one token, so a `$` can decide whether a quote
        // opens a string. Lines with `$` take the full lexer to stay exact.
        if memchr::memchr(b'$', &self.b[self.i..]).is_some() {
            return self.bash(LineState::START);
        }
        while self.i < self.b.len() {
            let Some(p) = memchr::memchr3(b'"', b'\'', b'#', &self.b[self.i..]) else {
                break;
            };
            self.i += p;
            match self.b[self.i] {
                b'#' => {
                    if self.i == 0 || is_space(self.b[self.i - 1]) {
                        return LineState::START;
                    }
                    self.i += 1;
                }
                b'"' | b'\'' => {
                    let q = self.b[self.i];
                    self.i += 1;
                    if !self.quoted(q, q == b'"') {
                        return LineState::new(if q == b'"' { M_STR_DQ } else { M_STR_SQ }, 0);
                    }
                }
                _ => self.i += 1,
            }
        }
        LineState::START
    }

    fn html_end_state(&mut self, state: LineState) -> LineState {
        let mut in_tag = false;
        match state.mode {
            M_BLOCK_COMMENT => {
                if !self.until("-->", false) {
                    return state;
                }
            }
            M_HTML_TAG => in_tag = true,
            _ => {}
        }
        while self.i < self.b.len() {
            if in_tag {
                let Some(p) = memchr::memchr3(b'>', b'"', b'\'', &self.b[self.i..]) else {
                    break;
                };
                self.i += p;
                let c = self.b[self.i];
                if c == b'>' {
                    self.i += 1;
                    in_tag = false;
                } else {
                    self.i += 1;
                    self.quoted(c, false);
                }
            } else {
                let Some(p) = memchr::memchr(b'<', &self.b[self.i..]) else {
                    break;
                };
                self.i += p;
                if self.at("<!--") {
                    self.i += 4;
                    if !self.until("-->", false) {
                        return LineState::new(M_BLOCK_COMMENT, 1);
                    }
                } else if matches!(self.peek(1), Some(b'!' | b'?')) {
                    self.i += 2;
                    self.take_name(false);
                    in_tag = true;
                } else if self
                    .peek(1)
                    .is_some_and(|d| d.is_ascii_alphabetic() || d == b'/')
                {
                    self.i += 1;
                    if self.peek(0) == Some(b'/') {
                        self.i += 1;
                    }
                    while self.i < self.b.len()
                        && (is_name_char(self.b[self.i])
                            || matches!(self.b[self.i], b'-' | b':' | b'.'))
                    {
                        self.i += 1;
                    }
                    in_tag = true;
                } else {
                    self.i += 1;
                }
            }
        }
        if in_tag {
            LineState::new(M_HTML_TAG, 0)
        } else {
            LineState::START
        }
    }

    fn css_end_state(&mut self, state: LineState) -> LineState {
        let mut depth = state.depth;
        if state.mode == M_BLOCK_COMMENT {
            let start = self.i;
            if self.block_comment(start, "/*", "*/", false, 1) > 0 {
                return state;
            }
        }
        let rest = &self.b[self.i..];
        if memchr::memchr3(b'/', b'{', b'}', rest).is_none() {
            return LineState::new(M_NORMAL, depth);
        }
        // `//` inside a rule block depends on `in_value` (`:` vs `;`), so fall
        // back to the full CSS lexer only on the rare lines containing `//`.
        if rest.windows(2).any(|w| w == b"//") {
            return self.css(LineState::new(M_NORMAL, depth));
        }
        let has_quotes = memchr::memchr2(b'"', b'\'', rest).is_some();
        while self.i < self.b.len() {
            let tail = &self.b[self.i..];
            let found = if has_quotes {
                match memchr::memchr3(b'/', b'{', b'}', tail) {
                    Some(a) => Some(memchr::memchr2(b'"', b'\'', &tail[..a]).unwrap_or(a)),
                    None => memchr::memchr2(b'"', b'\'', tail),
                }
            } else {
                memchr::memchr3(b'/', b'{', b'}', tail)
            };
            let Some(p) = found else {
                break;
            };
            self.i += p;
            match self.b[self.i] {
                b'/' => {
                    if self.at("/*") {
                        let start = self.i;
                        self.i += 2;
                        if self.block_comment(start, "/*", "*/", false, 1) > 0 {
                            return LineState::new(M_BLOCK_COMMENT, depth);
                        }
                    } else {
                        self.i += 1;
                    }
                }
                b'{' => {
                    depth = depth.saturating_add(1);
                    self.i += 1;
                }
                b'}' => {
                    depth = depth.saturating_sub(1);
                    self.i += 1;
                }
                q @ (b'"' | b'\'') => {
                    self.i += 1;
                    self.quoted(q, true);
                }
                _ => self.i += 1,
            }
        }
        LineState::new(M_NORMAL, depth)
    }

    /// Finish whatever multi-line token `state` says is open. Returns the
    /// state to return if it is still open at the end of the line.
    fn resume(&mut self, spec: &Spec, state: LineState) -> Option<LineState> {
        let start = self.i;
        let (closed, kind) = match state.mode {
            M_NORMAL => return None,
            M_BLOCK_COMMENT => {
                let (open, close) = spec.block_comment.unwrap_or(("/*", "*/"));
                let depth = self.block_comment(
                    start,
                    open,
                    close,
                    spec.nested_comments,
                    state.depth.max(1),
                );
                return (depth > 0).then_some(LineState::new(M_BLOCK_COMMENT, depth));
            }
            M_STR_DQ => (self.quoted(b'"', true), TokenKind::String),
            M_STR_SQ => (self.quoted(b'\'', true), TokenKind::String),
            M_TRIPLE_DQ => (self.until("\"\"\"", true), TokenKind::String),
            M_TRIPLE_SQ => (self.until("'''", true), TokenKind::String),
            M_TEMPLATE => (self.quoted(b'`', true), TokenKind::String),
            M_RAW => (self.raw_string(state.depth), TokenKind::String),
            M_RAW_BACKTICK => (self.quoted(b'`', false), TokenKind::String),
            _ => return None,
        };
        self.emit(start, self.i, kind);
        (!closed).then_some(state)
    }

    fn generic(&mut self, spec: &Spec, state: LineState) -> LineState {
        if let Some(open) = self.resume(spec, state) {
            return open;
        }
        let n = self.b.len();
        let mut line_start = true;
        // What the next name is, after `fn`, `class` ...
        let mut next_name: Option<TokenKind> = None;
        while self.i < n {
            let c = self.b[self.i];
            if is_space(c) {
                self.i += 1;
                continue;
            }
            let first = line_start;
            line_start = false;
            let start = self.i;

            if spec.line_comments.iter().any(|lc| self.at(lc)) {
                self.emit(start, n, TokenKind::Comment);
                self.i = n;
                break;
            }
            if let Some((open, close)) = spec.block_comment {
                if self.at(open) {
                    self.i = start + open.len();
                    let depth = self.block_comment(start, open, close, spec.nested_comments, 1);
                    if depth > 0 {
                        return LineState::new(M_BLOCK_COMMENT, depth);
                    }
                    continue;
                }
            }
            if spec.regex_literals
                && c == b'/'
                && js_regex_may_start(self.b, start)
                && self.regex_literal()
            {
                self.emit(start, self.i, TokenKind::String);
                next_name = None;
                continue;
            }
            if spec.preprocessor && first && c == b'#' {
                self.preprocessor_line();
                break;
            }
            if spec.rust
                && c == b'#'
                && matches!(
                    (self.peek(1), self.peek(2)),
                    (Some(b'['), _) | (Some(b'!'), Some(b'['))
                )
            {
                self.attribute();
                self.emit(start, self.i, TokenKind::Property);
                continue;
            }
            if spec.triple_quotes
                && (self.at("\"\"\"")
                    || (spec.single_quote == SingleQuote::String && self.at("'''")))
            {
                let dq = c == b'"';
                self.i += 3;
                let closed = self.until(if dq { "\"\"\"" } else { "'''" }, true);
                self.emit(start, self.i, TokenKind::String);
                if !closed {
                    return LineState::new(if dq { M_TRIPLE_DQ } else { M_TRIPLE_SQ }, 0);
                }
                continue;
            }
            if c == b'"' {
                self.i += 1;
                let closed = self.quoted(b'"', true);
                let kind = if spec.string_keys && self.followed_by_colon() {
                    TokenKind::Property
                } else {
                    TokenKind::String
                };
                self.emit(start, self.i, kind);
                if !closed && spec.dq_multiline {
                    return LineState::new(M_STR_DQ, 0);
                }
                continue;
            }
            if c == b'\'' {
                match spec.single_quote {
                    SingleQuote::String => {
                        self.i += 1;
                        self.quoted(b'\'', true);
                        self.emit(start, self.i, TokenKind::String);
                        continue;
                    }
                    SingleQuote::Char => {
                        if let Some(kind) = self.char_literal(spec.rust) {
                            self.emit(start, self.i, kind);
                            continue;
                        }
                    }
                    SingleQuote::Plain => {}
                }
            }
            if c == b'`' {
                match spec.backtick {
                    Backtick::Template | Backtick::Raw => {
                        let raw = spec.backtick == Backtick::Raw;
                        self.i += 1;
                        let closed = self.quoted(b'`', !raw);
                        self.emit(start, self.i, TokenKind::String);
                        if !closed {
                            return LineState::new(
                                if raw { M_RAW_BACKTICK } else { M_TEMPLATE },
                                0,
                            );
                        }
                        continue;
                    }
                    Backtick::None => {}
                }
            }
            if c.is_ascii_digit() || (c == b'.' && self.peek(1).is_some_and(|d| d.is_ascii_digit()))
            {
                self.number();
                next_name = None;
                continue;
            }
            if spec.at_names && c == b'@' && self.peek(1).is_some_and(is_name_start) {
                self.i += 1;
                loop {
                    self.take_name(false);
                    if self.peek(0) == Some(b'.') && self.peek(1).is_some_and(is_name_start) {
                        self.i += 1;
                    } else {
                        break;
                    }
                }
                self.emit(start, self.i, TokenKind::Function);
                continue;
            }
            if is_name_start(c) || (spec.dollar_names && c == b'$') {
                if let Some(state) = self.name(spec, &mut next_name) {
                    return state;
                }
                continue;
            }
            next_name = None;
            self.skip_other();
        }
        LineState::START
    }

    fn followed_by_colon(&self) -> bool {
        let mut j = self.i;
        while j < self.b.len() && is_space(self.b[j]) {
            j += 1;
        }
        self.b.get(j) == Some(&b':')
    }

    /// `'x'`, `'\n'`, `'\u{1F600}'`; in Rust a lone `'a` is a lifetime.
    /// Advances past it and returns its colour, or `None` when it is
    /// neither (the quote is then plain text).
    fn char_literal(&mut self, rust: bool) -> Option<TokenKind> {
        let start = self.i;
        let rest = &self.b[start + 1..];
        if rest.first() == Some(&b'\\') {
            // Skip the escaped character itself, so `'\''` closes on the
            // second quote rather than the escaped one.
            if let Some(p) = rest.get(2..).and_then(|r| memchr::memchr(b'\'', r)) {
                self.i = start + 1 + 2 + p + 1;
                return Some(TokenKind::String);
            }
            return None;
        }
        // One char (possibly multi-byte) then a closing quote.
        let char_len = std::str::from_utf8(&rest[..rest.len().min(4)])
            .ok()
            .or_else(|| {
                (1..=rest.len().min(4))
                    .rev()
                    .find_map(|l| std::str::from_utf8(&rest[..l]).ok())
            })
            .and_then(|s| s.chars().next())
            .map_or(0, char::len_utf8);
        if char_len > 0 && rest.get(char_len) == Some(&b'\'') {
            self.i = start + 1 + char_len + 1;
            return Some(TokenKind::String);
        }
        if rust && rest.first().is_some_and(|&c| is_name_start(c)) {
            self.i += 1;
            self.take_name(false);
            return Some(TokenKind::Type);
        }
        None
    }

    fn preprocessor_line(&mut self) {
        let n = self.b.len();
        let start = self.i;
        self.i += 1;
        self.skip_space();
        let word_start = self.take_name(false);
        let word = &self.b[word_start..self.i];
        self.emit(start, self.i, TokenKind::Keyword);
        self.skip_space();
        if word == b"include" || word == b"import" {
            if let Some(&q) = self.b.get(self.i) {
                if q == b'<' || q == b'"' {
                    let s = self.i;
                    self.i += 1;
                    self.quoted(if q == b'<' { b'>' } else { b'"' }, false);
                    self.emit(s, self.i, TokenKind::String);
                }
            }
        }
        // Colour the rest (a `#define` body) as ordinary C, on this line only.
        while self.i < n {
            let c = self.b[self.i];
            if self.at("//") {
                self.emit(self.i, n, TokenKind::Comment);
                self.i = n;
            } else if c == b'"' {
                let s = self.i;
                self.i += 1;
                self.quoted(b'"', true);
                self.emit(s, self.i, TokenKind::String);
            } else if c.is_ascii_digit() {
                self.number();
            } else if is_name_start(c) {
                let s = self.take_name(false);
                if is_all_caps(std::str::from_utf8(&self.b[s..self.i]).unwrap_or("")) {
                    self.emit(s, self.i, TokenKind::Constant);
                }
            } else {
                self.skip_other();
            }
        }
    }

    /// A name at `self.i`. Returns a state when it opened a multi-line
    /// string (Rust raw strings).
    fn name(&mut self, spec: &Spec, next_name: &mut Option<TokenKind>) -> Option<LineState> {
        let start = self.take_name(spec.dollar_names);
        let end = self.i;
        let word = std::str::from_utf8(&self.b[start..end]).unwrap_or("");
        let next = self.peek(0);

        // String prefixes: Rust b"", r"", r#""#, br""; Python f"", rb"" ...
        if spec.rust
            && matches!(word, "r" | "br" | "b" | "c" | "cr")
            && matches!(next, Some(b'"' | b'#'))
        {
            if word.contains('r') {
                let mut hashes = 0u8;
                while self.peek(0) == Some(b'#') {
                    hashes = hashes.saturating_add(1);
                    self.i += 1;
                }
                if self.peek(0) == Some(b'"') {
                    self.i += 1;
                    let closed = self.raw_string(hashes);
                    self.emit(start, self.i, TokenKind::String);
                    return (!closed).then_some(LineState::new(M_RAW, hashes));
                }
                self.i = end;
            } else if next == Some(b'"') {
                self.i += 1;
                let closed = self.quoted(b'"', true);
                self.emit(start, self.i, TokenKind::String);
                return (!closed).then_some(LineState::new(M_STR_DQ, 0));
            }
        }
        if spec.rust && word == "b" && next == Some(b'\'') && self.char_literal(false).is_some() {
            self.emit(start, self.i, TokenKind::String);
            return None;
        }
        if spec.py_prefixes
            && word.len() <= 2
            && word
                .bytes()
                .all(|c| matches!(c.to_ascii_lowercase(), b'r' | b'b' | b'f' | b'u'))
            && matches!(next, Some(b'"' | b'\''))
        {
            let q = next.unwrap_or(b'"');
            let triple = self.b[end..].starts_with(if q == b'"' { b"\"\"\"" } else { b"'''" });
            if triple {
                self.i = end + 3;
                let closed = self.until(if q == b'"' { "\"\"\"" } else { "'''" }, true);
                self.emit(start, self.i, TokenKind::String);
                return (!closed).then_some(LineState::new(
                    if q == b'"' { M_TRIPLE_DQ } else { M_TRIPLE_SQ },
                    0,
                ));
            }
            self.i = end + 1;
            self.quoted(q, true);
            self.emit(start, self.i, TokenKind::String);
            return None;
        }

        let mut lower = [0u8; 24];
        let key = if spec.case_insensitive {
            ascii_lower(word, &mut lower).unwrap_or(word)
        } else {
            word
        };
        let intro = next_name.take();
        let kind = if in_list(spec.keywords, key) {
            if in_list(spec.fn_intro, key) {
                *next_name = Some(TokenKind::Function);
            } else if in_list(spec.type_intro, key) {
                *next_name = Some(TokenKind::Type);
            }
            Some(TokenKind::Keyword)
        } else if in_list(spec.constants, key) {
            Some(TokenKind::Constant)
        } else if in_list(spec.types, key) {
            Some(TokenKind::Type)
        } else if let Some(kind) = intro {
            Some(kind)
        } else if next == Some(b'(') {
            Some(TokenKind::Function)
        } else if spec.rust
            && next == Some(b'!')
            && matches!(self.peek(1), Some(b'(' | b'[' | b'{'))
        {
            self.i += 1;
            Some(TokenKind::Function)
        } else if is_all_caps(word) {
            Some(TokenKind::Constant)
        } else if spec.caps_are_types && word.as_bytes()[0].is_ascii_uppercase() {
            Some(TokenKind::Type)
        } else {
            None
        };
        if let Some(kind) = kind {
            self.emit(start, self.i, kind);
        }
        None
    }
}

impl Lexer<'_, '_> {
    fn bash(&mut self, state: LineState) -> LineState {
        let n = self.b.len();
        if state.mode == M_HEREDOC {
            // The body is text, whatever quotes it holds, up to the marker.
            if heredoc_ends(self.b, state) {
                let start = self.b.iter().take_while(|&&c| c == b'\t').count();
                self.emit(start, n, TokenKind::Keyword);
                return LineState::START;
            }
            self.emit(0, n, TokenKind::String);
            return state;
        }
        // A here-document opened on this line starts on the next one.
        let mut heredoc: Option<LineState> = None;
        // How many `((` arithmetic groups are open on this line: in them,
        // `a << b` is a shift, not a here-document.
        let mut arith: u32 = 0;
        match state.mode {
            M_STR_DQ | M_STR_SQ => {
                let start = self.i;
                let closed = if state.mode == M_STR_DQ {
                    self.quoted(b'"', true)
                } else {
                    self.quoted(b'\'', false)
                };
                self.emit(start, self.i, TokenKind::String);
                if !closed {
                    return state;
                }
            }
            _ => {}
        }
        // A command name is expected at the start and after `|`, `;`, `&&` ...
        let mut command = self.i == 0;
        while self.i < n {
            let c = self.b[self.i];
            if is_space(c) {
                self.i += 1;
                continue;
            }
            let start = self.i;
            let after_space = start == 0 || is_space(self.b[start - 1]);
            match c {
                b'#' if after_space => {
                    self.emit(start, n, TokenKind::Comment);
                    self.i = n;
                }
                b'"' | b'\'' => {
                    self.i += 1;
                    let closed = self.quoted(c, c == b'"');
                    self.emit(start, self.i, TokenKind::String);
                    if !closed {
                        return LineState::new(if c == b'"' { M_STR_DQ } else { M_STR_SQ }, 0);
                    }
                    command = false;
                }
                b'$' => {
                    self.i += 1;
                    match self.peek(0) {
                        Some(b'{') => {
                            self.quoted(b'}', false);
                        }
                        Some(b'(') => {}
                        Some(d) if is_name_start(d) => {
                            self.take_name(false);
                        }
                        Some(d)
                            if d.is_ascii_digit()
                                || matches!(d, b'@' | b'*' | b'#' | b'?' | b'$' | b'!' | b'-') =>
                        {
                            self.i += 1;
                        }
                        _ => {}
                    }
                    self.emit(start, self.i, TokenKind::Property);
                    command = false;
                }
                b'-' => {
                    // An option such as `-n` or `--force`.
                    while self.i < n
                        && !is_space(self.b[self.i])
                        && !matches!(self.b[self.i], b';' | b'|' | b'"' | b'\'')
                    {
                        self.i += 1;
                    }
                    command = false;
                }
                b'<' if self.peek(1) == Some(b'<') => {
                    self.i += 2;
                    if arith > 0 {
                        // A shift, as in `$(( a << b ))`.
                    } else if self.peek(0) == Some(b'<') {
                        // `<<<` is a here-string, on this line.
                        self.i += 1;
                    } else {
                        let strip_tabs = self.peek(0) == Some(b'-');
                        if strip_tabs {
                            self.i += 1;
                        }
                        self.skip_space();
                        if let Some(tag) = self.heredoc_marker() {
                            heredoc.get_or_insert(LineState::heredoc(strip_tabs, tag));
                        }
                    }
                    command = false;
                }
                b'(' if self.peek(1) == Some(b'(') => {
                    // `((` or `$((`: arithmetic up to the matching `))`.
                    self.i += 2;
                    arith += 1;
                    command = false;
                }
                b')' if arith > 0 && self.peek(1) == Some(b')') => {
                    self.i += 2;
                    arith -= 1;
                    command = false;
                }
                b'|' | b';' | b'&' | b'(' | b'`' | b'{' => {
                    self.i += 1;
                    command = true;
                }
                _ if c.is_ascii_digit() && after_space => {
                    while self.i < n && self.b[self.i].is_ascii_digit() {
                        self.i += 1;
                    }
                    if self.i == n
                        || is_space(self.b[self.i])
                        || matches!(self.b[self.i], b';' | b')')
                    {
                        self.emit(start, self.i, TokenKind::Number);
                    }
                    command = false;
                }
                _ if is_name_start(c) => {
                    while self.i < n
                        && (is_name_char(self.b[self.i])
                            || matches!(self.b[self.i], b'-' | b'.' | b'/'))
                    {
                        self.i += 1;
                    }
                    let word = std::str::from_utf8(&self.b[start..self.i]).unwrap_or("");
                    if self.peek(0) == Some(b'=') {
                        self.emit(start, self.i, TokenKind::Property);
                        command = false;
                    } else if in_list(SH_KW, word) {
                        self.emit(start, self.i, TokenKind::Keyword);
                        command = true;
                    } else if command {
                        let kind = if in_list(SH_BUILTIN, word) {
                            TokenKind::Keyword
                        } else {
                            TokenKind::Function
                        };
                        self.emit(start, self.i, kind);
                        command = false;
                    } else if self.peek(0) == Some(b'(') && self.peek(1) == Some(b')') {
                        self.emit(start, self.i, TokenKind::Function);
                    }
                }
                _ => {
                    self.skip_other();
                }
            }
        }
        heredoc.unwrap_or(LineState::START)
    }

    /// After `<<`: a here-document's end marker (`EOF`, `\EOF`, `'EOF'`
    /// or `"EOF"`), coloured as a string, and its [`heredoc_tag`]. `None`,
    /// and nothing taken, when none follows (as in `1 << 2`).
    fn heredoc_marker(&mut self) -> Option<u16> {
        let start = self.i;
        let n = self.b.len();
        let marker = match self.peek(0)? {
            q @ (b'\'' | b'"') => {
                let len = memchr::memchr(q, &self.b[start + 1..])?;
                self.i = start + len + 2;
                &self.b[start + 1..start + 1 + len]
            }
            c if is_name_start(c) || c == b'\\' => {
                let from = start + usize::from(c == b'\\');
                let mut j = from;
                while j < n
                    && !is_space(self.b[j])
                    && !matches!(
                        self.b[j],
                        b';' | b'|' | b'&' | b'<' | b'>' | b'(' | b')' | b'"' | b'\''
                    )
                {
                    j += 1;
                }
                self.i = j;
                &self.b[from..j]
            }
            _ => return None,
        };
        if marker.is_empty() {
            self.i = start;
            return None;
        }
        let tag = heredoc_tag(marker);
        self.emit(start, self.i, TokenKind::String);
        Some(tag)
    }

    fn html(&mut self, state: LineState) -> LineState {
        let n = self.b.len();
        let mut in_tag = false;
        match state.mode {
            M_BLOCK_COMMENT => {
                let start = self.i;
                if self.until("-->", false) {
                    self.emit(start, self.i, TokenKind::Comment);
                } else {
                    self.emit(start, n, TokenKind::Comment);
                    return state;
                }
            }
            M_HTML_TAG => in_tag = true,
            _ => {}
        }
        while self.i < n {
            let c = self.b[self.i];
            let start = self.i;
            if in_tag {
                if is_space(c) {
                    self.i += 1;
                } else if c == b'>'
                    || (c == b'/' && self.peek(1) == Some(b'>'))
                    || (c == b'?' && self.peek(1) == Some(b'>'))
                {
                    self.i += if c == b'>' { 1 } else { 2 };
                    self.emit(start, self.i, TokenKind::Tag);
                    in_tag = false;
                } else if c == b'"' || c == b'\'' {
                    self.i += 1;
                    self.quoted(c, false);
                    self.emit(start, self.i, TokenKind::String);
                } else if c == b'=' {
                    self.i += 1;
                    // Unquoted attribute value.
                    let v = self.i;
                    while self.i < n
                        && !is_space(self.b[self.i])
                        && !matches!(self.b[self.i], b'>' | b'"' | b'\'')
                    {
                        self.i += 1;
                    }
                    self.emit(v, self.i, TokenKind::String);
                } else {
                    while self.i < n
                        && !is_space(self.b[self.i])
                        && !matches!(self.b[self.i], b'=' | b'>' | b'/' | b'"' | b'\'')
                    {
                        self.i += 1;
                    }
                    if self.i == start {
                        self.skip_other();
                    } else {
                        self.emit(start, self.i, TokenKind::Property);
                    }
                }
                continue;
            }
            match c {
                b'<' if self.at("<!--") => {
                    self.i += 4;
                    if !self.until("-->", false) {
                        self.emit(start, n, TokenKind::Comment);
                        return LineState::new(M_BLOCK_COMMENT, 1);
                    }
                    self.emit(start, self.i, TokenKind::Comment);
                }
                b'<' if matches!(self.peek(1), Some(b'!' | b'?')) => {
                    self.i += 2;
                    self.take_name(false);
                    self.emit(start, self.i, TokenKind::Keyword);
                    in_tag = true;
                }
                b'<' if self
                    .peek(1)
                    .is_some_and(|d| d.is_ascii_alphabetic() || d == b'/') =>
                {
                    self.i += 1;
                    if self.peek(0) == Some(b'/') {
                        self.i += 1;
                    }
                    while self.i < n
                        && (is_name_char(self.b[self.i])
                            || matches!(self.b[self.i], b'-' | b':' | b'.'))
                    {
                        self.i += 1;
                    }
                    self.emit(start, self.i, TokenKind::Tag);
                    in_tag = true;
                }
                b'&' => {
                    self.i += 1;
                    while self.i < n
                        && (self.b[self.i].is_ascii_alphanumeric() || self.b[self.i] == b'#')
                    {
                        self.i += 1;
                    }
                    if self.peek(0) == Some(b';') && self.i > start + 1 {
                        self.i += 1;
                        self.emit(start, self.i, TokenKind::Constant);
                    }
                }
                _ => self.skip_other(),
            }
        }
        if in_tag {
            LineState::new(M_HTML_TAG, 0)
        } else {
            LineState::START
        }
    }

    fn css(&mut self, state: LineState) -> LineState {
        let n = self.b.len();
        let mut depth = state.depth;
        if state.mode == M_BLOCK_COMMENT {
            let start = self.i;
            if self.block_comment(start, "/*", "*/", false, 1) > 0 {
                return state;
            }
        }
        // Inside a block, a name followed by `:` is a property and what
        // follows it, up to `;`, is its value.
        let mut in_value = false;
        while self.i < n {
            let c = self.b[self.i];
            let start = self.i;
            if is_space(c) {
                self.i += 1;
                continue;
            }
            if self.at("/*") {
                self.i += 2;
                if self.block_comment(start, "/*", "*/", false, 1) > 0 {
                    return LineState::new(M_BLOCK_COMMENT, depth);
                }
                continue;
            }
            if self.at("//") && depth > 0 && !in_value {
                self.emit(start, n, TokenKind::Comment);
                break;
            }
            match c {
                b'{' => {
                    depth = depth.saturating_add(1);
                    in_value = false;
                    self.i += 1;
                }
                b'}' => {
                    depth = depth.saturating_sub(1);
                    in_value = false;
                    self.i += 1;
                }
                b';' => {
                    in_value = false;
                    self.i += 1;
                }
                b'"' | b'\'' => {
                    self.i += 1;
                    self.quoted(c, true);
                    self.emit(start, self.i, TokenKind::String);
                }
                b'@' => {
                    self.i += 1;
                    while self.i < n && (is_name_char(self.b[self.i]) || self.b[self.i] == b'-') {
                        self.i += 1;
                    }
                    self.emit(start, self.i, TokenKind::Keyword);
                }
                b'!' if self.b[self.i + 1..].starts_with(b"important") => {
                    self.i += 10;
                    self.emit(start, self.i, TokenKind::Keyword);
                }
                b'#' if in_value => {
                    self.i += 1;
                    while self.i < n && self.b[self.i].is_ascii_alphanumeric() {
                        self.i += 1;
                    }
                    self.emit(start, self.i, TokenKind::Number);
                }
                b'.' | b'#'
                    if !in_value && self.peek(1).is_some_and(|d| is_name_start(d) || d == b'-') =>
                {
                    self.i += 1;
                    self.css_name();
                    self.emit(start, self.i, TokenKind::Type);
                }
                b':' if !in_value && depth > 0 => {
                    in_value = true;
                    self.i += 1;
                }
                b':' if !in_value => {
                    self.i += 1;
                    if self.peek(0) == Some(b':') {
                        self.i += 1;
                    }
                    self.css_name();
                    self.emit(start, self.i, TokenKind::Keyword);
                }
                b'-' | b'+' | b'.'
                    if self.peek(1).is_some_and(|d| d.is_ascii_digit()) && in_value =>
                {
                    self.i += 1;
                    self.css_number(start);
                }
                _ if c.is_ascii_digit() => {
                    self.css_number(start);
                }
                _ if is_name_start(c)
                    || (c == b'-'
                        && self.peek(1).is_some_and(|d| is_name_start(d) || d == b'-')) =>
                {
                    self.css_name();
                    if in_value {
                        let kind = if self.peek(0) == Some(b'(') {
                            TokenKind::Function
                        } else {
                            TokenKind::Constant
                        };
                        self.emit(start, self.i, kind);
                    } else if depth > 0 && self.followed_by_colon() && self.css_colon_is_property()
                    {
                        self.emit(start, self.i, TokenKind::Property);
                    } else {
                        self.emit(start, self.i, TokenKind::Tag);
                    }
                }
                _ => self.skip_other(),
            }
        }
        LineState::new(M_NORMAL, depth)
    }

    fn css_name(&mut self) {
        while self.i < self.b.len() && (is_name_char(self.b[self.i]) || self.b[self.i] == b'-') {
            self.i += 1;
        }
    }

    fn css_number(&mut self, start: usize) {
        while self.i < self.b.len()
            && (self.b[self.i].is_ascii_alphanumeric() || matches!(self.b[self.i], b'.' | b'%'))
        {
            self.i += 1;
        }
        self.emit(start, self.i, TokenKind::Number);
    }

    /// `color: red` or `color:red;` is a declaration; `a:hover {` in a
    /// nested rule is a selector.
    fn css_colon_is_property(&self) -> bool {
        let rest = &self.b[self.i..];
        let brace = memchr::memchr(b'{', rest);
        let semi = memchr::memchr2(b';', b'}', rest);
        match (brace, semi) {
            (Some(b), Some(s)) => s < b,
            (Some(_), None) => false,
            _ => true,
        }
    }

    fn yaml(&mut self) -> LineState {
        let n = self.b.len();
        self.skip_space();
        let start = self.i;
        if self.at("---") || self.at("...") {
            self.emit(start, n, TokenKind::Keyword);
            return LineState::START;
        }
        // List markers.
        while self.peek(0) == Some(b'-') && matches!(self.peek(1), None | Some(b' ' | b'\t')) {
            self.i += 1;
            self.skip_space();
        }
        // `key:` (plain or quoted).
        let key_start = self.i;
        match self.peek(0) {
            Some(q @ (b'"' | b'\'')) => {
                self.i += 1;
                self.quoted(q, q == b'"');
            }
            Some(b'#') | None => {}
            _ => {
                while self.i < n {
                    let c = self.b[self.i];
                    if c == b':' && matches!(self.b.get(self.i + 1), None | Some(b' ' | b'\t')) {
                        break;
                    }
                    if c == b'#' && self.i > key_start && is_space(self.b[self.i - 1]) {
                        break;
                    }
                    self.i += 1;
                }
            }
        }
        if self.peek(0) == Some(b':') && matches!(self.b.get(self.i + 1), None | Some(b' ' | b'\t'))
        {
            self.emit(key_start, self.i, TokenKind::Property);
            self.i += 1;
        } else {
            self.i = key_start;
        }
        self.yaml_value();
        LineState::START
    }

    fn yaml_value(&mut self) {
        let n = self.b.len();
        self.skip_space();
        while self.i < n {
            let c = self.b[self.i];
            let start = self.i;
            match c {
                b'#' if start == 0 || is_space(self.b[start - 1]) => {
                    self.emit(start, n, TokenKind::Comment);
                    return;
                }
                b'"' | b'\'' => {
                    self.i += 1;
                    self.quoted(c, c == b'"');
                    self.emit(start, self.i, TokenKind::String);
                }
                b'&' | b'*' if self.peek(1).is_some_and(is_name_start) => {
                    self.i += 1;
                    self.take_name(false);
                    self.emit(start, self.i, TokenKind::Type);
                }
                b'!' => {
                    while self.i < n && !is_space(self.b[self.i]) {
                        self.i += 1;
                    }
                    self.emit(start, self.i, TokenKind::Keyword);
                }
                b'|' | b'>'
                    if self.b[start + 1..]
                        .iter()
                        .all(|&d| matches!(d, b'-' | b'+' | b' ' | b'\t' | b'0'..=b'9')) =>
                {
                    self.i = n;
                    self.emit(start, n, TokenKind::Keyword);
                }
                b'[' | b']' | b'{' | b'}' | b',' | b' ' | b'\t' => {
                    self.i += 1;
                }
                _ => {
                    // A plain scalar runs to ` #`, or to `,` `]` `}` in flow style.
                    while self.i < n {
                        let d = self.b[self.i];
                        if matches!(d, b',' | b']' | b'}')
                            || (d == b'#' && is_space(self.b[self.i - 1]))
                        {
                            break;
                        }
                        self.i += 1;
                    }
                    let mut end = self.i;
                    while end > start && is_space(self.b[end - 1]) {
                        end -= 1;
                    }
                    let word = std::str::from_utf8(&self.b[start..end]).unwrap_or("");
                    let kind = yaml_scalar_kind(word);
                    self.emit(start, end, kind);
                }
            }
        }
    }

    fn markdown(&mut self) -> LineState {
        let n = self.b.len();
        self.skip_space();
        let start = self.i;
        let hashes = self.b[start..].iter().take_while(|&&c| c == b'#').count();
        if (1..=6).contains(&hashes)
            && matches!(self.b.get(start + hashes), None | Some(b' ' | b'\t'))
        {
            self.emit(start, n, TokenKind::Keyword);
            return LineState::START;
        }
        if self.at("```") || self.at("~~~") {
            self.emit(start, n, TokenKind::Keyword);
            return LineState::START;
        }
        while self.peek(0) == Some(b'>') {
            self.i += 1;
            self.skip_space();
        }
        if self.i > start {
            self.emit(start, self.i, TokenKind::Comment);
        }
        // List marker.
        let m = self.i;
        let digits = self.b[m..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count();
        let marker_len = if matches!(self.peek(0), Some(b'-' | b'*' | b'+')) {
            1
        } else if digits > 0 && matches!(self.b.get(m + digits), Some(b'.' | b')')) {
            digits + 1
        } else {
            0
        };
        if marker_len > 0 && matches!(self.b.get(m + marker_len), None | Some(b' ' | b'\t')) {
            self.i += marker_len;
            self.emit(m, self.i, TokenKind::Keyword);
        }
        let mut cached_rbracket: Option<Option<usize>> = None;
        while self.i < n {
            let c = self.b[self.i];
            let start = self.i;
            match c {
                b'`' => {
                    let ticks = self.b[start..].iter().take_while(|&&d| d == b'`').count();
                    self.i += ticks;
                    if self.until_backticks(ticks) {
                        self.emit(start, self.i, TokenKind::String);
                    } else {
                        // No closing run: the backticks are text and the rest
                        // of the line is still coloured.
                        self.i = start + ticks;
                    }
                }
                b'_' if start > 0 && self.b[start - 1].is_ascii_alphanumeric() => {
                    self.i += 1;
                }
                b'*' | b'_' => {
                    let run = self.b[start..].iter().take_while(|&&d| d == c).count();
                    self.i += run;
                    self.emit(start, self.i, TokenKind::Constant);
                }
                b'[' => {
                    let next_close = match cached_rbracket {
                        Some(Some(pos)) if pos >= start => Some(pos),
                        Some(None) => None,
                        _ => {
                            let found = memchr::memchr(b']', &self.b[start..]).map(|p| start + p);
                            cached_rbracket = Some(found);
                            found
                        }
                    };
                    if let Some(close_pos) = next_close {
                        let end = close_pos + 1;
                        if self.b.get(end) == Some(&b'(') {
                            self.emit(start, end, TokenKind::Property);
                            self.i = end;
                            let url_end =
                                memchr::memchr(b')', &self.b[end..]).map_or(n, |p| end + p + 1);
                            self.emit(end, url_end, TokenKind::String);
                            self.i = url_end;
                            continue;
                        }
                    }
                    self.i += 1;
                }
                b'<' if self.b[start..].starts_with(b"<http") => {
                    let end = memchr::memchr(b'>', &self.b[start..]).map_or(n, |p| start + p + 1);
                    self.emit(start, end, TokenKind::String);
                    self.i = end;
                }
                _ => self.skip_other(),
            }
        }
        LineState::START
    }
}

fn yaml_scalar_kind(word: &str) -> TokenKind {
    match word {
        "true" | "false" | "True" | "False" | "TRUE" | "FALSE" | "yes" | "no" | "on" | "off"
        | "null" | "Null" | "NULL" | "~" => TokenKind::Constant,
        _ if is_number_word(word) => TokenKind::Number,
        _ => TokenKind::String,
    }
}

fn is_number_word(word: &str) -> bool {
    let w = word.strip_prefix(['-', '+']).unwrap_or(word);
    !w.is_empty()
        && w.as_bytes()[0].is_ascii_digit()
        && w.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_'))
        && (w
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'e' | b'E'))
            || w.starts_with("0x")
            || w.starts_with("0o"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Render spans as `kind:text` pieces for compact snapshots.
    fn show(lang: Lang, lines: &[&str]) -> Vec<String> {
        let mut state = LineState::START;
        let mut out = Vec::new();
        for line in lines {
            let mut spans = Vec::new();
            let next = highlight_line(lang, state, line, &mut spans);
            assert_eq!(
                next,
                line_end_state(lang, state, line),
                "end state differs for {line:?}"
            );
            state = next;
            let mut prev = 0;
            for s in &spans {
                assert!(
                    s.start as usize >= prev && s.end > s.start,
                    "spans overlap in {line:?}"
                );
                assert!(
                    line.is_char_boundary(s.start as usize)
                        && line.is_char_boundary(s.end as usize)
                );
                prev = s.end as usize;
                out.push(format!(
                    "{}:{}",
                    s.kind.css_class().trim_start_matches("hl-"),
                    &line[s.start as usize..s.end as usize]
                ));
            }
        }
        out
    }

    #[test]
    fn js_regex_literals_hide_comment_and_quote_openers() {
        for lang in [Lang::JavaScript, Lang::TypeScript] {
            // `/*` inside a regex opens no comment, so the next line is code.
            let shown = show(lang, &["const re = /\\/*/g;", "let x = 1;"]);
            assert!(shown.contains(&"str:/\\/*/g".to_string()), "{shown:?}");
            assert!(shown.contains(&"kw:let".to_string()), "{shown:?}");
            assert!(!shown.iter().any(|s| s.starts_with("com:")), "{shown:?}");
            // Quotes, backticks and `/` inside a class stay in the regex.
            let shown = show(lang, &["if (/[/'`\"]/.test(s)) return /a/i;", "f(1);"]);
            assert_eq!(shown[1], "str:/[/'`\"]/", "{shown:?}");
            assert!(shown.contains(&"str:/a/i".to_string()), "{shown:?}");
            assert!(shown.contains(&"num:1".to_string()), "{shown:?}");
            // After a name, a number or `)`, `/` divides.
            let shown = show(lang, &["a = b / c / d; e = (f) / 2 / g;"]);
            assert!(!shown.iter().any(|s| s.starts_with("str:")), "{shown:?}");
            // A `/` with no closing one on the line is no regex either.
            let shown = show(lang, &["x = / 2", "/* c */ y"]);
            assert!(shown.contains(&"com:/* c */".to_string()), "{shown:?}");
            // A line that goes on dividing, `/ b`, opens no regex either, so
            // a block comment after it still opens.
            let shown = show(
                lang,
                &[
                    "const avg = total",
                    "  / count /* per item",
                    "  */ ;",
                    "let z = 1;",
                ],
            );
            assert!(shown.contains(&"com:/* per item".to_string()), "{shown:?}");
            assert!(shown.contains(&"kw:let".to_string()), "{shown:?}");
            assert!(!shown.iter().any(|s| s.starts_with("str:")), "{shown:?}");
            // A regex first on the line still is one.
            let shown = show(lang, &["/ab/.test(s) && f();"]);
            assert_eq!(shown[0], "str:/ab/", "{shown:?}");
        }
    }

    #[test]
    fn bash_heredoc_bodies_are_text_up_to_their_marker() {
        let shown = show(
            Lang::Bash,
            &["cat <<EOF > out.txt", "it's here", "EOF", "echo ok"],
        );
        assert_eq!(
            shown,
            ["fn:cat", "str:EOF", "str:it's here", "kw:EOF", "kw:echo",],
        );
        // `<<-` allows tabs before the marker; a quoted marker works too,
        // and a line that only starts with the marker doesn't end it.
        let shown = show(
            Lang::Bash,
            &["  cat <<- 'END'", "don't", "END of it", "\tEND", "ls"],
        );
        assert_eq!(
            shown,
            [
                "fn:cat",
                "str:'END'",
                "str:don't",
                "str:END of it",
                "kw:END",
                "fn:ls",
            ],
        );
        // A here-string and a shift open nothing.
        let shown = show(Lang::Bash, &["read x <<< \"$y\"; echo $((1 << 2))", "ls"]);
        assert_eq!(shown.last().map(String::as_str), Some("fn:ls"));
        // Nor does a shift by a name inside `$(( ))` or `(( ))`, while a
        // here-document after the arithmetic still opens.
        for line in [
            "echo $((a << b))",
            "(( mask = 1 << bit ))",
            "x=$(( (y << z) + 1 ))",
        ] {
            let shown = show(Lang::Bash, &[line, "ls"]);
            assert_eq!(shown.last().map(String::as_str), Some("fn:ls"), "{line}");
        }
        let shown = show(
            Lang::Bash,
            &["n=$((a << b)); cat <<EOF", "it's", "EOF", "ls"],
        );
        assert!(shown.contains(&"str:it's".to_string()), "{shown:?}");
        assert_eq!(shown.last().map(String::as_str), Some("fn:ls"), "{shown:?}");
    }

    #[test]
    fn escaped_quote_char_literal_closes_on_its_own_quote() {
        assert_eq!(
            show(Lang::Rust, &[r#"match c { '\''|'"' => {} }"#, "let x = 1;"]),
            ["kw:match", r"str:'\''", r#"str:'"'"#, "kw:let", "num:1"]
        );
        assert_eq!(
            show(Lang::C, &[r"char c = '\\';"]),
            ["ty:char", r"str:'\\'"]
        );
    }

    #[test]
    fn rust_attribute_skips_brackets_in_strings() {
        assert_eq!(
            show(
                Lang::Rust,
                &[
                    r#"#[doc = "see [Vec]"]"#,
                    "#[cfg(all(a, b))] fn x() {}",
                    "let y = 2;"
                ]
            ),
            [
                r#"prop:#[doc = "see [Vec]"]"#,
                "prop:#[cfg(all(a, b))]",
                "kw:fn",
                "fn:x",
                "kw:let",
                "num:2"
            ]
        );
        assert_eq!(
            show(Lang::Rust, &[r##"#![doc = r#"a]"#] let"##]),
            [r##"prop:#![doc = r#"a]"#]"##, "kw:let"]
        );
    }

    #[test]
    fn word_lists_are_sorted() {
        for list in [
            RUST_KW,
            RUST_TY,
            RUST_CONST,
            PY_KW,
            PY_TY,
            PY_CONST,
            JS_KW,
            JS_CONST,
            TS_KW,
            TS_TY,
            C_KW,
            C_TY,
            C_CONST,
            CPP_KW,
            CPP_TY,
            CPP_CONST,
            JAVA_KW,
            JAVA_TY,
            JAVA_CONST,
            GO_KW,
            GO_TY,
            GO_CONST,
            SQL_KW,
            SQL_TY,
            SQL_CONST,
            SH_KW,
            SH_BUILTIN,
            JSON_CONST,
            JS_REGEX_AFTER,
        ] {
            assert!(list.windows(2).all(|w| w[0] < w[1]), "unsorted: {list:?}");
        }
    }

    #[test]
    fn fence_names() {
        assert_eq!(Lang::from_fence_info("rust"), Some(Lang::Rust));
        assert_eq!(Lang::from_fence_info("Py title=x"), Some(Lang::Python));
        assert_eq!(Lang::from_fence_info("ts"), Some(Lang::TypeScript));
        assert_eq!(Lang::from_fence_info("c++"), Some(Lang::Cpp));
        assert_eq!(Lang::from_fence_info("yml"), Some(Lang::Yaml));
        assert_eq!(Lang::from_fence_info("brainfuck"), None);
        assert_eq!(Lang::from_fence_info(""), None);
    }

    #[test]
    fn rust() {
        assert_eq!(
            show(
                Lang::Rust,
                &[
                    "fn main() -> u32 { let s = \"hi\"; // done",
                    "/* a",
                    " b */ MAX_LEN + 0x1F }"
                ]
            ),
            [
                "kw:fn",
                "fn:main",
                "ty:u32",
                "kw:let",
                "str:\"hi\"",
                "com:// done",
                "com:/* a",
                "com: b */",
                "con:MAX_LEN",
                "num:0x1F"
            ]
        );
        assert_eq!(
            show(Lang::Rust, &["#[derive(Debug)] struct A<'a>(&'a str);"])[0],
            "prop:#[derive(Debug)]"
        );
        assert_eq!(
            show(
                Lang::Rust,
                &["let r = r#\"x", "y\"#; println!(\"{}\", 'c');"]
            ),
            [
                "kw:let",
                "str:r#\"x",
                "str:y\"#",
                "fn:println!",
                "str:\"{}\"",
                "str:'c'"
            ]
        );
        assert_eq!(
            show(Lang::Rust, &["/* a /* b */ c", "*/ x"]),
            ["com:/* a /* b */ c", "com:*/"]
        );
    }

    #[test]
    fn python() {
        assert_eq!(
            show(
                Lang::Python,
                &[
                    "def f(x=None):",
                    "    \"\"\"doc",
                    "    \"\"\" ; return f'{x}' # c",
                    "@dataclass"
                ]
            ),
            [
                "kw:def",
                "fn:f",
                "con:None",
                "str:\"\"\"doc",
                "str:    \"\"\"",
                "kw:return",
                "str:f'{x}'",
                "com:# c",
                "fn:@dataclass"
            ]
        );
    }

    #[test]
    fn javascript_and_typescript() {
        assert_eq!(
            show(
                Lang::JavaScript,
                &["const a = `x ${b}", "y`; if (a === true) foo(1.5e3);"]
            ),
            [
                "kw:const",
                "str:`x ${b}",
                "str:y`",
                "kw:if",
                "con:true",
                "fn:foo",
                "num:1.5e3"
            ]
        );
        let ts = show(Lang::TypeScript, &["interface P { n: number }"]);
        assert!(
            ts.contains(&"kw:interface".to_string()) && ts.contains(&"ty:number".to_string()),
            "{ts:?}"
        );
    }

    #[test]
    fn json() {
        assert_eq!(
            show(
                Lang::Json,
                &["{\"a\": \"b\", \"n\": -1, \"t\": true, \"z\": null}"]
            ),
            [
                "prop:\"a\"",
                "str:\"b\"",
                "prop:\"n\"",
                "num:1",
                "prop:\"t\"",
                "con:true",
                "prop:\"z\"",
                "con:null"
            ]
        );
    }

    #[test]
    fn c_family() {
        assert_eq!(
            show(
                Lang::C,
                &["#include <stdio.h>", "int main(void) { return 0; }"]
            ),
            [
                "kw:#include",
                "str:<stdio.h>",
                "ty:int",
                "fn:main",
                "ty:void",
                "kw:return",
                "num:0"
            ]
        );
        let cpp = show(Lang::Cpp, &["std::vector<int> v; auto x = nullptr;"]);
        assert!(
            cpp.contains(&"kw:auto".to_string()) && cpp.contains(&"con:nullptr".to_string()),
            "{cpp:?}"
        );
        let java = show(
            Lang::Java,
            &["public class A { @Override String s = \"x\"; }"],
        );
        assert!(
            java.contains(&"fn:@Override".to_string()) && java.contains(&"ty:String".to_string()),
            "{java:?}"
        );
        let go = show(
            Lang::Go,
            &["func main() { s := `raw", "x`; fmt.Println(nil) }"],
        );
        assert!(
            go.contains(&"str:`raw".to_string()) && go.contains(&"str:x`".to_string()),
            "{go:?}"
        );
        assert!(go.contains(&"con:nil".to_string()), "{go:?}");
    }

    #[test]
    fn sql() {
        assert_eq!(
            show(Lang::Sql, &["SELECT name FROM users WHERE id = 1 -- c"]),
            ["kw:SELECT", "kw:FROM", "kw:WHERE", "num:1", "com:-- c"]
        );
    }

    #[test]
    fn bash() {
        assert_eq!(
            show(
                Lang::Bash,
                &[
                    "export X=1 # set",
                    "if [ -n \"$X",
                    "\" ]; then echo ${X} | grep a; fi"
                ]
            ),
            [
                "kw:export",
                "prop:X",
                "com:# set",
                "kw:if",
                "str:\"$X",
                "str:\"",
                "kw:then",
                "kw:echo",
                "prop:${X}",
                "fn:grep",
                "kw:fi"
            ]
        );
    }

    #[test]
    fn html() {
        assert_eq!(
            show(
                Lang::Html,
                &["<!-- c", "--><a href=\"/x\"", " class=b>hi &amp; bye</a>"]
            ),
            [
                "com:<!-- c",
                "com:-->",
                "tag:<a",
                "prop:href",
                "str:\"/x\"",
                "prop:class",
                "str:b",
                "tag:>",
                "con:&amp;",
                "tag:</a>"
            ]
        );
    }

    #[test]
    fn css() {
        assert_eq!(
            show(
                Lang::Css,
                &[
                    "a:hover, .btn #id {",
                    "  color: #fff !important; /* c */",
                    "  width: calc(100% - 2px);",
                    "}"
                ]
            ),
            [
                "tag:a",
                "kw::hover",
                "ty:.btn",
                "ty:#id",
                "prop:color",
                "num:#fff",
                "kw:!important",
                "com:/* c */",
                "prop:width",
                "fn:calc",
                "num:100%",
                "num:2px"
            ]
        );
    }

    #[test]
    fn yaml() {
        assert_eq!(
            show(
                Lang::Yaml,
                &["---", "name: \"x\" # c", "- on: [push, 3]", "  ref: &a ~"]
            ),
            [
                "kw:---",
                "prop:name",
                "str:\"x\"",
                "com:# c",
                "prop:on",
                "str:push",
                "num:3",
                "prop:ref",
                "ty:&a",
                "con:~"
            ]
        );
    }

    #[test]
    fn markdown_unclosed_backticks_leave_the_rest_coloured() {
        assert_eq!(show(Lang::Markdown, &["a ` b **c**"]), ["con:**", "con:**"]);
    }

    #[test]
    fn markdown() {
        assert_eq!(
            show(
                Lang::Markdown,
                &["# Title", "- a `code` [l](u) **b**", "> quote"]
            ),
            [
                "kw:# Title",
                "kw:-",
                "str:`code`",
                "prop:[l]",
                "str:(u)",
                "con:**",
                "con:**",
                "com:> "
            ]
        );
    }

    #[test]
    fn non_ascii_stays_on_char_boundaries() {
        for lang in [
            Lang::Rust,
            Lang::Python,
            Lang::Bash,
            Lang::Html,
            Lang::Css,
            Lang::Yaml,
            Lang::Markdown,
            Lang::Sql,
        ] {
            show(
                lang,
                &["é = \"ü\" // ñ é𝒳", "# 日本 <é> é: ü", "/* 𝒳 */ $é"],
            );
        }
    }

    #[test]
    fn unknown_text_never_panics() {
        let junk = [
            "\"", "'", "`", "/*", "*/", "r#\"", "<!--", "<a", "${", "#", "\\", "\"\"\"", "&", "-",
            ">", "[", "!",
        ];
        for lang in [
            Lang::Rust,
            Lang::Python,
            Lang::JavaScript,
            Lang::TypeScript,
            Lang::Json,
            Lang::Html,
            Lang::Css,
            Lang::Bash,
            Lang::C,
            Lang::Cpp,
            Lang::Java,
            Lang::Go,
            Lang::Sql,
            Lang::Yaml,
            Lang::Markdown,
        ] {
            for a in junk {
                for b in junk {
                    show(lang, &[&format!("{a}{b}"), &format!("x{b}{a}"), "y"]);
                }
            }
        }
    }

    #[test]
    fn line_end_state_matches_highlight_line() {
        let all_langs = [
            Lang::Rust,
            Lang::Python,
            Lang::JavaScript,
            Lang::TypeScript,
            Lang::Json,
            Lang::Html,
            Lang::Css,
            Lang::Bash,
            Lang::C,
            Lang::Cpp,
            Lang::Java,
            Lang::Go,
            Lang::Sql,
            Lang::Yaml,
            Lang::Markdown,
        ];
        let states = [
            LineState::START,
            LineState::new(M_BLOCK_COMMENT, 1),
            LineState::new(M_BLOCK_COMMENT, 2),
            LineState::new(M_STR_DQ, 0),
            LineState::new(M_STR_SQ, 0),
            LineState::new(M_TRIPLE_DQ, 0),
            LineState::new(M_TRIPLE_SQ, 0),
            LineState::new(M_TEMPLATE, 0),
            LineState::new(M_RAW, 0),
            LineState::new(M_RAW, 1),
            LineState::new(M_RAW, 2),
            LineState::new(M_RAW_BACKTICK, 0),
            LineState::new(M_HTML_TAG, 0),
            LineState::new(M_NORMAL, 1),
            LineState::new(M_NORMAL, 2),
        ];
        let samples = [
            "",
            "    let value_0 = compute(\"text\", 0) /* note */ + other; // tail",
            "/* open",
            "/* outer /* inner */ still",
            "*/ after /* open2",
            "\"unclosed",
            "\"escaped \\\" still open",
            "\"closed\" /* open",
            "'\"' /* open",
            "'\\'' \"open",
            "'r\"not raw",
            "'br#\"not raw",
            "b'\"' r#\"open",
            "b'x r\"open",
            "r\"raw \\\" closed",
            "r\"raw open",
            "br##\"raw open",
            "cr#\"closed\"# /* open",
            "0br\"not raw \\\"",
            "foo_r\"not raw \\\"",
            "r##[attr] /* open",
            "#[doc = \"/* not comment\"] let x = 1;",
            "#![cfg(foo = r#\"/*\"#)] \"open",
            "#define FOO /* not multiline",
            "*/ #define BAR /* not multiline",
            "\"\"\"triple open",
            "'''triple sq open",
            "f\"\"\"py triple",
            "r'''py triple''' # \"\"\" comment",
            "\"str with /*\" + `tmpl",
            "`tmpl \\` open",
            "`raw \\` closed",
            "-- sql comment /* not open",
            "'sql string /* not open'",
            "echo ${foo\"bar} 'open",
            "echo foo#bar \"open",
            "echo foo # \"not open",
            "./configure --prefix=${PREFIX:-\"/usr/local",
            "curl -d${BODY:-'{\"a\": 1",
            "git commit -m${MSG:-\"wip",
            "echo $${x} \"open",
            "<div data=\"a>b\" title='c>d'",
            "<!-- comment",
            "--> <span",
            "a=\"x>y\"> <!-- open",
            "body { color: \"/*\"; /* open",
            "  color: red; // { not open",
            "  a:hover { // /* not open",
            "  } } /* open",
            "é = \"ü\" // ñ é𝒳",
            "\"\"\"\"\"",
            "r###\"a\"##b\"###",
        ];
        let mut spans = Vec::new();
        for lang in all_langs {
            for state in states {
                for line in samples {
                    spans.clear();
                    let expected = highlight_line(lang, state, line, &mut spans);
                    let got = line_end_state(lang, state, line);
                    assert_eq!(
                        got, expected,
                        "mismatch for {lang:?} from {state:?} on {line:?}"
                    );
                }
            }
        }
    }

    /// The same check on random lines: each language's own openers and closers
    /// next to each other in every order, each line starting in the state the
    /// one before it left, as in a real block.
    #[test]
    fn line_end_state_matches_highlight_line_on_random_lines() {
        const LANGS: [Lang; 15] = [
            Lang::Rust,
            Lang::Python,
            Lang::JavaScript,
            Lang::TypeScript,
            Lang::Json,
            Lang::Html,
            Lang::Css,
            Lang::Bash,
            Lang::C,
            Lang::Cpp,
            Lang::Java,
            Lang::Go,
            Lang::Sql,
            Lang::Yaml,
            Lang::Markdown,
        ];
        const PIECES: [&str; 72] = [
            "\"",
            "'",
            "`",
            "\\",
            "/",
            "*",
            "#",
            "-",
            "<",
            ">",
            "!",
            "$",
            "{",
            "}",
            "(",
            ")",
            "[",
            "]",
            ":",
            ";",
            "=",
            ",",
            ".",
            "&",
            "|",
            "@",
            "?",
            "%",
            " ",
            " ",
            " ",
            "\t",
            "//",
            "/*",
            "*/",
            "--",
            "<!--",
            "-->",
            "\"\"\"",
            "'''",
            "```",
            "<<",
            "<<-",
            "EOF",
            "$((",
            "))",
            "${",
            "#[",
            "#![",
            "r",
            "b",
            "br",
            "c",
            "f",
            "u",
            "R",
            "'a",
            "0",
            "1.5e-3",
            "0x",
            "x",
            "if",
            "fn",
            "return",
            "class",
            "div",
            "url(",
            "://",
            "\u{e9}",
            "\u{1f600}",
            "/>",
            "$$",
        ];
        // The same lines on every run; a failure prints the ones that matter.
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut below = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let mut spans = Vec::new();
        let mut multi_line = 0;
        for lang in LANGS {
            let mut state = LineState::START;
            for n in 0..20_000 {
                // Start over now and then, so one long comment or string
                // doesn't take up the whole run.
                if n % 8 == 0 {
                    state = LineState::START;
                }
                let line: String = (0..1 + below(12)).map(|_| PIECES[below(72)]).collect();
                spans.clear();
                let expected = highlight_line(lang, state, &line, &mut spans);
                assert_eq!(
                    line_end_state(lang, state, &line),
                    expected,
                    "mismatch for {lang:?} from {state:?} on {line:?}"
                );
                multi_line += usize::from(expected != LineState::START);
                state = expected;
            }
        }
        // Lines that leave something open are the ones worth comparing.
        assert!(multi_line > 10_000, "only {multi_line} lines stayed open");
    }

    #[test]
    fn pathological_js_regex_and_markdown_brackets_stay_linear() {
        let js = Lang::from_fence_info("js").unwrap();
        let mut out = Vec::new();
        for line in [
            "/[".repeat(8192),
            format!("{}]", "/[".repeat(4000)),
            format!("{}]x[/[a/", "/[".repeat(4000)),
        ] {
            out.clear();
            let started = std::time::Instant::now();
            highlight_line(js, LineState::START, &line, &mut out);
            assert!(
                started.elapsed() < std::time::Duration::from_millis(500),
                "JS line ({} B) took {:?}",
                line.len(),
                started.elapsed()
            );
        }
        // Real regex after an unclosed `/[` must still highlight identically.
        out.clear();
        highlight_line(js, LineState::START, "/[=/b/", &mut out);
        assert!(
            out.iter().any(
                |s| s.kind == TokenKind::String && (s.start as usize..s.end as usize) == (3..6)
            ),
            "expected /b/ regex span in {out:?}"
        );

        for line in [
            "[".repeat(16384),
            format!("{}]", "[".repeat(16384)),
            format!("{}](u)", "[".repeat(16384)),
        ] {
            out.clear();
            let started = std::time::Instant::now();
            highlight_line(Lang::Markdown, LineState::START, &line, &mut out);
            assert!(
                started.elapsed() < std::time::Duration::from_millis(500),
                "Markdown line ({} B) took {:?}",
                line.len(),
                started.elapsed()
            );
        }
    }

    #[test]
    #[ignore = "timing"]
    fn plan_fix_bench_highlight_linear() {
        let js = Lang::from_fence_info("js").unwrap();
        let mut out = Vec::new();
        for n in [2048usize, 4096, 8192] {
            let line = "/[".repeat(n);
            out.clear();
            let t0 = std::time::Instant::now();
            highlight_line(js, LineState::START, &line, &mut out);
            println!(
                "[B2-js] '/[' x {n} ({} B): took={:?}, spans={}",
                line.len(),
                t0.elapsed(),
                out.len()
            );
        }
        for n in [4096usize, 8192, 16384] {
            let line = "[".repeat(n);
            out.clear();
            let t0 = std::time::Instant::now();
            highlight_line(Lang::Markdown, LineState::START, &line, &mut out);
            println!(
                "[B2-md] '[' x {n} ({} B): took={:?}, spans={}",
                line.len(),
                t0.elapsed(),
                out.len()
            );
        }
    }
}
