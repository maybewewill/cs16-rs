//! Deterministic, `#![forbid(unsafe_code)]`, zero-dependency 9-language syntax highlighter
//! for the `cs16-rs` `/docs/` Developer Portal and `/mods/` Plugin Hub.
//!
//! Covers all 5 Modding SDK languages (`Python 3`, `Rust`, `C++20`, `Go`, `AMX Mod X Pawn`)
//! plus 4 Config & Tooling languages (`TOML`, `Bash / Shell`, `JSON`, `GoldSrc Console / CFG`).
//!
//! Every character emitted outside semantic `<span class="tok-...">` wrappers is strictly
//! HTML-escaped (`&`, `<`, `>`, `"`, `'`), guaranteeing zero XSS or malformed tag corruption
//! even on C++ templates (`std::vector<int>`), Pawn includes (`#include <amxmodx>`), or
//! shell redirections (`&&`, `>`).

use std::fmt::Write as _;

/// Supported languages for deterministic server-side & client-side syntax highlighting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lang {
    Python,
    Rust,
    Cpp,
    Go,
    Pawn,
    Toml,
    Bash,
    Json,
    Cfg,
}

impl Lang {
    /// Parses a language key or filename extension into a [`Lang`].
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "py" | "python" | "python3" | "pyi" => Self::Python,
            "rs" | "rust" => Self::Rust,
            "cpp" | "c++" | "cxx" | "cc" | "hpp" | "h" | "c" => Self::Cpp,
            "go" | "golang" => Self::Go,
            "pawn" | "sma" | "amxx" | "inc" => Self::Pawn,
            "toml" => Self::Toml,
            "bash" | "sh" | "shell" | "zsh" | "cli" | "caddy" | "dockerfile" => Self::Bash,
            "json" | "jsonc" => Self::Json,
            "cfg" | "console" | "goldsrc" | "rc" | "txt" => Self::Cfg,
            _ => Self::Cfg,
        }
    }

    /// Canonical lowercase key used in `data-lang` and CSS classes (`language-*`).
    pub const fn key(self) -> &'static str {
        match self {
            Self::Python => "py",
            Self::Rust => "rust",
            Self::Cpp => "cpp",
            Self::Go => "go",
            Self::Pawn => "pawn",
            Self::Toml => "toml",
            Self::Bash => "bash",
            Self::Json => "json",
            Self::Cfg => "cfg",
        }
    }

    /// Human-readable pill label shown in Mintlify/VitePress code block headers.
    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::Python => "PYTHON 3",
            Self::Rust => "RUST",
            Self::Cpp => "C++20",
            Self::Go => "GO",
            Self::Pawn => "AMXX PAWN",
            Self::Toml => "TOML",
            Self::Bash => "BASH",
            Self::Json => "JSON",
            Self::Cfg => "GOLDSRC CFG",
        }
    }
}

/// Semantic token classes matching the Tokyo-Night / GoldSrc-Amber dark IDE theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tok {
    Kw,
    Ty,
    Fn,
    Str,
    Num,
    Cmt,
    Mac,
    Op,
    Var,
}

impl Tok {
    const fn class_name(self) -> &'static str {
        match self {
            Self::Kw => "tok-kw",
            Self::Ty => "tok-ty",
            Self::Fn => "tok-fn",
            Self::Str => "tok-str",
            Self::Num => "tok-num",
            Self::Cmt => "tok-cmt",
            Self::Mac => "tok-mac",
            Self::Op => "tok-op",
            Self::Var => "tok-var",
        }
    }
}

fn push_escaped(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
}

fn push_tok(out: &mut String, kind: Tok, text: &str) {
    if text.is_empty() {
        return;
    }
    let _ = write!(out, r#"<span class="{}">"#, kind.class_name());
    push_escaped(out, text);
    out.push_str("</span>");
}

/// Highlights `code` in `lang`, returning safe HTML with `<span class="tok-...">` spans.
pub fn highlight(lang: Lang, code: &str) -> String {
    let mut out = String::with_capacity(code.len() * 2 + 64);
    match lang {
        Lang::Python => lex_python(code, &mut out),
        Lang::Rust => lex_c_like(code, Lang::Rust, &mut out),
        Lang::Cpp => lex_c_like(code, Lang::Cpp, &mut out),
        Lang::Go => lex_c_like(code, Lang::Go, &mut out),
        Lang::Pawn => lex_c_like(code, Lang::Pawn, &mut out),
        Lang::Toml => lex_toml(code, &mut out),
        Lang::Bash => lex_bash(code, &mut out),
        Lang::Json => lex_json(code, &mut out),
        Lang::Cfg => lex_cfg(code, &mut out),
    }
    out
}

/// Convenience wrapper accepting a string language tag (`"py"`, `"rust"`, `"amxx"`, etc.).
pub fn highlight_str(lang: &str, code: &str) -> String {
    highlight(Lang::parse(lang), code)
}

/// Builds a matching HTML line-number gutter (`1..=N`) for multi-line code blocks.
pub fn render_line_gutter(code: &str) -> String {
    let lines = code.lines().count().max(1);
    if lines < 2 {
        return String::new();
    }
    let mut out = String::with_capacity(lines * 16 + 48);
    out.push_str(r#"<div class="code-gutter" aria-hidden="true">"#);
    for n in 1..=lines {
        let _ = write!(out, "<span>{n}</span>");
    }
    out.push_str("</div>");
    out
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn next_non_ws(bytes: &[u8], mut i: usize) -> Option<u8> {
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    bytes.get(i).copied()
}

fn scan_number(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    if i + 1 < bytes.len()
        && bytes[i] == b'0'
        && matches!(bytes[i + 1], b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
    {
        i += 2;
        while i < bytes.len() && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
            i += 1;
        }
        return i;
    }
    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
        i += 1;
    }
    if i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
        i += 1;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            i += 1;
        }
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        let mut j = i + 1;
        if j < bytes.len() && matches!(bytes[j], b'+' | b'-') {
            j += 1;
        }
        if j < bytes.len() && bytes[j].is_ascii_digit() {
            i = j;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                i += 1;
            }
        }
    }
    // Numeric suffixes like `f`, `u8`, `i32`, `usize`, `f32`
    if i < bytes.len() && bytes[i].is_ascii_alphabetic() {
        let suf_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let suf = &bytes[suf_start..i];
        if !matches!(
            suf,
            b"f" | b"F"
                | b"u"
                | b"U"
                | b"l"
                | b"L"
                | b"ul"
                | b"UL"
                | b"ull"
                | b"ULL"
                | b"f32"
                | b"f64"
                | b"i8"
                | b"i16"
                | b"i32"
                | b"i64"
                | b"isize"
                | b"u8"
                | b"u16"
                | b"u32"
                | b"u64"
                | b"usize"
        ) {
            i = suf_start;
        }
    }
    i
}

fn scan_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        if bytes[i] == b'\n' && quote != b'`' {
            return i;
        }
        i += 1;
    }
    bytes.len()
}

fn scan_triple_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 3;
    while i + 2 < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == quote && bytes[i + 1] == quote && bytes[i + 2] == quote {
            return i + 3;
        }
        i += 1;
    }
    bytes.len()
}

fn is_pascal_type(ident: &str) -> bool {
    let mut chars = ident.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_uppercase() && chars.any(|c| c.is_ascii_lowercase())
}

fn is_operator_byte(b: u8) -> bool {
    matches!(
        b,
        b'+' | b'-'
            | b'*'
            | b'/'
            | b'%'
            | b'='
            | b'!'
            | b'<'
            | b'>'
            | b'&'
            | b'|'
            | b'^'
            | b'~'
            | b':'
            | b'?'
    )
}

fn scan_operator(bytes: &[u8], start: usize) -> usize {
    let b0 = bytes[start];
    if start + 1 < bytes.len() {
        let b1 = bytes[start + 1];
        if matches!(
            (b0, b1),
            (b'-', b'>')
                | (b'=', b'>')
                | (b':', b':')
                | (b':', b'=')
                | (b'=', b'=')
                | (b'!', b'=')
                | (b'<', b'=')
                | (b'>', b'=')
                | (b'&', b'&')
                | (b'|', b'|')
                | (b'<', b'<')
                | (b'>', b'>')
                | (b'+', b'=')
                | (b'-', b'=')
                | (b'*', b'=')
                | (b'/', b'=')
                | (b'+', b'+')
                | (b'-', b'-')
                | (b'.', b'.')
        ) {
            return start + 2;
        }
    }
    start + 1
}

// ---------------------------------------------------------------------------
// Python 3 lexer
// ---------------------------------------------------------------------------

fn lex_python(code: &str, out: &mut String) {
    const PY_KW: &[&str] = &[
        "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
        "elif", "else", "except", "False", "finally", "for", "from", "global", "if", "import",
        "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return", "True",
        "try", "while", "with", "yield",
    ];
    const PY_TY: &[&str] = &[
        "int",
        "float",
        "str",
        "bool",
        "list",
        "dict",
        "set",
        "tuple",
        "bytes",
        "Optional",
        "Union",
        "Any",
        "Sequence",
        "Callable",
        "Vec3",
        "Rgb",
        "Rgba",
        "Player",
        "Entity",
        "Menu",
        "CustomWeapon",
        "WeaponId",
        "Armor",
        "Team",
        "Color",
        "HookAction",
        "HookPhase",
        "HookId",
        "Button",
        "RenderFx",
        "RenderMode",
        "Mod",
        "Vfx",
        "Storage",
        "Leaderboard",
    ];

    let bytes = code.as_bytes();
    let mut i = 0usize;
    let mut line_start = true;
    let mut after_def_or_class = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            out.push('\n');
            i += 1;
            line_start = true;
            after_def_or_class = false;
            continue;
        }
        if b == b' ' || b == b'\t' || b == b'\r' {
            out.push(b as char);
            i += 1;
            continue;
        }
        // Comments
        if b == b'#' {
            let end = bytes[i..]
                .iter()
                .position(|&c| c == b'\n')
                .map_or(bytes.len(), |p| i + p);
            push_tok(out, Tok::Cmt, &code[i..end]);
            i = end;
            line_start = false;
            continue;
        }
        // Decorators (@mod.hook, @cs16.info)
        if b == b'@' && line_start {
            let mut j = i + 1;
            while j < bytes.len() && (is_ident_cont(bytes[j]) || bytes[j] == b'.') {
                j += 1;
            }
            push_tok(out, Tok::Mac, &code[i..j]);
            i = j;
            line_start = false;
            continue;
        }
        line_start = false;

        // String prefixes: f"...", r"...", b"...", u"..."
        if matches!(b, b'f' | b'F' | b'r' | b'R' | b'b' | b'B' | b'u' | b'U')
            && i + 1 < bytes.len()
            && matches!(bytes[i + 1], b'"' | b'\'')
        {
            let q = bytes[i + 1];
            let end = if i + 3 < bytes.len() && bytes[i + 2] == q && bytes[i + 3] == q {
                scan_triple_quoted(bytes, i + 1, q)
            } else {
                scan_quoted(bytes, i + 1, q)
            };
            push_tok(out, Tok::Str, &code[i..end]);
            i = end;
            continue;
        }
        if b == b'"' || b == b'\'' {
            let end = if i + 2 < bytes.len() && bytes[i + 1] == b && bytes[i + 2] == b {
                scan_triple_quoted(bytes, i, b)
            } else {
                scan_quoted(bytes, i, b)
            };
            push_tok(out, Tok::Str, &code[i..end]);
            i = end;
            continue;
        }
        if b.is_ascii_digit() {
            let end = scan_number(bytes, i);
            push_tok(out, Tok::Num, &code[i..end]);
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let mut j = i + 1;
            while j < bytes.len() && is_ident_cont(bytes[j]) {
                j += 1;
            }
            let ident = &code[i..j];
            let tok = if PY_KW.contains(&ident) {
                after_def_or_class = ident == "def" || ident == "class";
                Tok::Kw
            } else if after_def_or_class {
                after_def_or_class = false;
                if is_pascal_type(ident) {
                    Tok::Ty
                } else {
                    Tok::Fn
                }
            } else if PY_TY.contains(&ident) || is_pascal_type(ident) {
                Tok::Ty
            } else if next_non_ws(bytes, j) == Some(b'(') {
                Tok::Fn
            } else {
                Tok::Var
            };
            push_tok(out, tok, ident);
            i = j;
            continue;
        }
        if is_operator_byte(b) {
            let end = scan_operator(bytes, i);
            push_tok(out, Tok::Op, &code[i..end]);
            i = end;
            continue;
        }
        // Single UTF-8 char passthrough
        let ch = code[i..].chars().next().unwrap();
        push_escaped(out, &code[i..i + ch.len_utf8()]);
        i += ch.len_utf8();
    }
}

// ---------------------------------------------------------------------------
// Rust, C++20, Go, AMX Mod X Pawn lexer
// ---------------------------------------------------------------------------

fn lex_c_like(code: &str, lang: Lang, out: &mut String) {
    const RUST_KW: &[&str] = &[
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
        "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
        "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait",
        "true", "type", "unsafe", "use", "where", "while",
    ];
    const RUST_TY: &[&str] = &[
        "bool",
        "char",
        "f32",
        "f64",
        "i8",
        "i16",
        "i32",
        "i64",
        "i128",
        "isize",
        "str",
        "u8",
        "u16",
        "u32",
        "u64",
        "u128",
        "usize",
        "Option",
        "Some",
        "None",
        "Result",
        "Ok",
        "Err",
        "String",
        "Vec",
        "Box",
        "Arc",
        "HostBridge",
        "MockHostBridge",
        "Player",
        "HookId",
        "HookPhase",
        "HookAction",
        "ArmorKind",
        "TeamKind",
        "AdminFlags",
        "CustomWeaponBuilder",
        "CustomWeaponSpec",
        "PaginatedMenu",
        "HudMessageSpec",
        "DhudMessageSpec",
        "VfxOp",
        "RpcValue",
    ];
    const CPP_KW: &[&str] = &[
        "alignas",
        "auto",
        "bool",
        "break",
        "case",
        "catch",
        "class",
        "const",
        "constexpr",
        "continue",
        "default",
        "delete",
        "do",
        "else",
        "enum",
        "explicit",
        "extern",
        "false",
        "for",
        "friend",
        "if",
        "inline",
        "namespace",
        "new",
        "noexcept",
        "nullptr",
        "operator",
        "override",
        "private",
        "protected",
        "public",
        "return",
        "sizeof",
        "static",
        "static_cast",
        "reinterpret_cast",
        "struct",
        "switch",
        "template",
        "this",
        "throw",
        "true",
        "try",
        "typedef",
        "typename",
        "using",
        "virtual",
        "void",
        "while",
    ];
    const CPP_TY: &[&str] = &[
        "char",
        "double",
        "float",
        "int",
        "long",
        "short",
        "signed",
        "unsigned",
        "int8_t",
        "int16_t",
        "int32_t",
        "int64_t",
        "uint8_t",
        "uint16_t",
        "uint32_t",
        "uint64_t",
        "size_t",
        "cs16",
        "Player",
        "Vec3",
        "Color",
        "Menu",
        "HookId",
        "HookPhase",
        "HookAction",
        "ArmorKind",
        "Team",
        "StrView",
    ];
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
        "false",
        "for",
        "func",
        "go",
        "goto",
        "if",
        "import",
        "interface",
        "iota",
        "map",
        "nil",
        "package",
        "range",
        "return",
        "select",
        "struct",
        "switch",
        "true",
        "type",
        "var",
    ];
    const GO_TY: &[&str] = &[
        "any",
        "bool",
        "byte",
        "error",
        "float32",
        "float64",
        "int",
        "int8",
        "int16",
        "int32",
        "int64",
        "rune",
        "string",
        "uint",
        "uint8",
        "uint16",
        "uint32",
        "uint64",
        "uintptr",
        "cs16mod",
        "Player",
        "Color",
        "Vec3",
        "HookAction",
        "KilledEvent",
        "Menu",
    ];
    const PAWN_KW: &[&str] = &[
        "public", "stock", "forward", "native", "new", "static", "const", "enum", "if", "else",
        "for", "while", "do", "switch", "case", "default", "return", "break", "continue", "sizeof",
        "true", "false", "tagof",
    ];
    const PAWN_TY: &[&str] = &[
        "Float",
        "bool",
        "Ham",
        "CsTeams",
        "CsArmorType",
        "PLUGIN_CONTINUE",
        "PLUGIN_HANDLED",
        "HAM_IGNORED",
        "HAM_HANDLED",
        "HAM_OVERRIDE",
        "HAM_SUPERCEDE",
        "ADMIN_LEVEL_H",
        "ADMIN_SLAY",
        "ADMIN_KICK",
        "ADMIN_BAN",
        "CS_ARMOR_VESTHELM",
        "CS_ARMOR_KEVLAR",
    ];

    let (kws, tys) = match lang {
        Lang::Rust => (RUST_KW, RUST_TY),
        Lang::Cpp => (CPP_KW, CPP_TY),
        Lang::Go => (GO_KW, GO_TY),
        Lang::Pawn => (PAWN_KW, PAWN_TY),
        _ => (RUST_KW, RUST_TY),
    };

    let bytes = code.as_bytes();
    let mut i = 0usize;
    let mut line_start = true;
    let mut expect_fn_name = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            out.push('\n');
            i += 1;
            line_start = true;
            expect_fn_name = false;
            continue;
        }
        if b == b' ' || b == b'\t' || b == b'\r' {
            out.push(b as char);
            i += 1;
            continue;
        }
        // Line comments (`//`) & Go build tags (`//go:build`)
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            let end = bytes[i..]
                .iter()
                .position(|&c| c == b'\n')
                .map_or(bytes.len(), |p| i + p);
            let slice = &code[i..end];
            if lang == Lang::Go && slice.starts_with("//go:") {
                push_tok(out, Tok::Mac, slice);
            } else {
                push_tok(out, Tok::Cmt, slice);
            }
            i = end;
            line_start = false;
            continue;
        }
        // Block comments (`/* ... */`)
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let mut j = i + 2;
            while j + 1 < bytes.len() && !(bytes[j] == b'*' && bytes[j + 1] == b'/') {
                j += 1;
            }
            let end = (j + 2).min(bytes.len());
            push_tok(out, Tok::Cmt, &code[i..end]);
            i = end;
            line_start = false;
            continue;
        }
        // Rust attributes (`#[...]` and `#![...]`)
        if lang == Lang::Rust
            && b == b'#'
            && i + 1 < bytes.len()
            && (bytes[i + 1] == b'['
                || (bytes[i + 1] == b'!' && i + 2 < bytes.len() && bytes[i + 2] == b'['))
        {
            let mut j = i + 1;
            let mut depth = 0i32;
            while j < bytes.len() {
                if bytes[j] == b'[' {
                    depth += 1;
                } else if bytes[j] == b']' {
                    depth -= 1;
                    if depth == 0 {
                        j += 1;
                        break;
                    }
                } else if bytes[j] == b'\n' {
                    break;
                }
                j += 1;
            }
            push_tok(out, Tok::Mac, &code[i..j]);
            i = j;
            line_start = false;
            continue;
        }
        // C++ / Pawn preprocessor directives (`#include <amxmodx>`, `#define ...`, `#pragma ...`)
        if matches!(lang, Lang::Cpp | Lang::Pawn) && b == b'#' && line_start {
            let mut j = i + 1;
            while j < bytes.len() && is_ident_cont(bytes[j]) {
                j += 1;
            }
            let dir = &code[i..j];
            push_tok(out, Tok::Mac, dir);
            i = j;
            line_start = false;
            // Highlight `<header>` or `"header"` immediately following `#include`
            if dir == "#include" {
                while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
                    out.push(bytes[i] as char);
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == b'<' {
                    let end = bytes[i..]
                        .iter()
                        .position(|&c| c == b'>' || c == b'\n')
                        .map_or(bytes.len(), |p| {
                            if bytes[i + p] == b'>' {
                                i + p + 1
                            } else {
                                i + p
                            }
                        });
                    push_tok(out, Tok::Str, &code[i..end]);
                    i = end;
                }
            }
            continue;
        }
        line_start = false;

        // Strings (double quotes, Go raw backticks, C++/Pawn/Rust char literals)
        if b == b'"' || (lang == Lang::Go && b == b'`') {
            let end = scan_quoted(bytes, i, b);
            push_tok(out, Tok::Str, &code[i..end]);
            i = end;
            continue;
        }
        if b == b'\'' {
            // Distinguish Rust lifetimes (`'a`, `'static`) from char literals (`'t'`, `'\n'`)
            if lang == Lang::Rust {
                let is_char =
                    (i + 2 < bytes.len() && bytes[i + 1] != b'\\' && bytes[i + 2] == b'\'')
                        || (i + 3 < bytes.len() && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'');
                if is_char {
                    let end = scan_quoted(bytes, i, b'\'');
                    push_tok(out, Tok::Str, &code[i..end]);
                    i = end;
                    continue;
                }
                let mut j = i + 1;
                while j < bytes.len() && is_ident_cont(bytes[j]) {
                    j += 1;
                }
                push_tok(out, Tok::Mac, &code[i..j]);
                i = j;
                continue;
            }
            let end = scan_quoted(bytes, i, b'\'');
            push_tok(out, Tok::Str, &code[i..end]);
            i = end;
            continue;
        }
        if b.is_ascii_digit() {
            let end = scan_number(bytes, i);
            push_tok(out, Tok::Num, &code[i..end]);
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let mut j = i + 1;
            while j < bytes.len() && is_ident_cont(bytes[j]) {
                j += 1;
            }
            // Rust macro invocation (`format!`, `vec!`, `cs16_wasm_exports!`)
            if lang == Lang::Rust && j < bytes.len() && bytes[j] == b'!' {
                push_tok(out, Tok::Mac, &code[i..j + 1]);
                i = j + 1;
                continue;
            }
            let ident = &code[i..j];
            let tok = if kws.contains(&ident) {
                expect_fn_name = matches!(ident, "fn" | "func" | "public" | "stock" | "forward");
                Tok::Kw
            } else if expect_fn_name {
                expect_fn_name = false;
                Tok::Fn
            } else if lang == Lang::Cpp && ident.starts_with("CS16_") {
                Tok::Mac
            } else if (lang == Lang::Pawn
                && (ident.starts_with("Ham_")
                    || ident.starts_with("HAM_")
                    || ident.starts_with("ADMIN_")
                    || ident.starts_with("CS_")))
                || tys.contains(&ident)
                || is_pascal_type(ident)
            {
                Tok::Ty
            } else if next_non_ws(bytes, j) == Some(b'(') {
                Tok::Fn
            } else {
                Tok::Var
            };
            push_tok(out, tok, ident);
            i = j;
            continue;
        }
        if is_operator_byte(b) {
            let end = scan_operator(bytes, i);
            push_tok(out, Tok::Op, &code[i..end]);
            i = end;
            continue;
        }
        let ch = code[i..].chars().next().unwrap();
        push_escaped(out, &code[i..i + ch.len_utf8()]);
        i += ch.len_utf8();
    }
}

// ---------------------------------------------------------------------------
// TOML lexer
// ---------------------------------------------------------------------------

fn lex_toml(code: &str, out: &mut String) {
    for (idx, line) in code.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let trimmed = line.trim_start();
        let lead = line.len() - trimmed.len();
        if lead > 0 {
            out.push_str(&line[..lead]);
        }
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            push_tok(out, Tok::Cmt, trimmed);
            continue;
        }
        if trimmed.starts_with('[') {
            if let Some(cmt_pos) = trimmed.find(" #") {
                push_tok(out, Tok::Ty, &trimmed[..cmt_pos]);
                push_tok(out, Tok::Cmt, &trimmed[cmt_pos..]);
            } else {
                push_tok(out, Tok::Ty, trimmed);
            }
            continue;
        }
        if let Some(eq_pos) = trimmed.find('=') {
            let key = trimmed[..eq_pos].trim_end();
            let key_pad = &trimmed[key.len()..eq_pos];
            push_tok(out, Tok::Var, key);
            out.push_str(key_pad);
            push_tok(out, Tok::Op, "=");
            lex_toml_value(&trimmed[eq_pos + 1..], out);
        } else {
            lex_toml_value(trimmed, out);
        }
    }
}

fn lex_toml_value(val: &str, out: &mut String) {
    let bytes = val.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'#' {
            push_tok(out, Tok::Cmt, &val[i..]);
            return;
        }
        if b == b'"' || b == b'\'' {
            let end = scan_quoted(bytes, i, b);
            push_tok(out, Tok::Str, &val[i..end]);
            i = end;
            continue;
        }
        if b.is_ascii_digit() || (b == b'-' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
        {
            let start = i;
            if b == b'-' {
                i += 1;
            }
            let end = scan_number(bytes, i);
            push_tok(out, Tok::Num, &val[start..end]);
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let mut j = i + 1;
            while j < bytes.len() && (is_ident_cont(bytes[j]) || bytes[j] == b'-') {
                j += 1;
            }
            let ident = &val[i..j];
            let tok = if matches!(ident, "true" | "false") {
                Tok::Kw
            } else {
                Tok::Var
            };
            push_tok(out, tok, ident);
            i = j;
            continue;
        }
        let ch = val[i..].chars().next().unwrap();
        push_escaped(out, &val[i..i + ch.len_utf8()]);
        i += ch.len_utf8();
    }
}

// ---------------------------------------------------------------------------
// JSON lexer
// ---------------------------------------------------------------------------

fn lex_json(code: &str, out: &mut String) {
    let bytes = code.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            let end = scan_quoted(bytes, i, b'"');
            let is_key = next_non_ws(bytes, end) == Some(b':');
            push_tok(out, if is_key { Tok::Var } else { Tok::Str }, &code[i..end]);
            i = end;
            continue;
        }
        if b.is_ascii_digit() || (b == b'-' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
        {
            let start = i;
            if b == b'-' {
                i += 1;
            }
            let end = scan_number(bytes, i);
            push_tok(out, Tok::Num, &code[start..end]);
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let mut j = i + 1;
            while j < bytes.len() && is_ident_cont(bytes[j]) {
                j += 1;
            }
            let ident = &code[i..j];
            let tok = if matches!(ident, "true" | "false" | "null") {
                Tok::Kw
            } else {
                Tok::Var
            };
            push_tok(out, tok, ident);
            i = j;
            continue;
        }
        if matches!(b, b':' | b',' | b'{' | b'}' | b'[' | b']') {
            push_tok(out, Tok::Op, &code[i..i + 1]);
            i += 1;
            continue;
        }
        let ch = code[i..].chars().next().unwrap();
        push_escaped(out, &code[i..i + ch.len_utf8()]);
        i += ch.len_utf8();
    }
}

// ---------------------------------------------------------------------------
// Bash / Shell lexer
// ---------------------------------------------------------------------------

fn lex_bash(code: &str, out: &mut String) {
    const BASH_KW: &[&str] = &[
        "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while", "case", "esac",
        "export", "local", "set", "unset", "cd", "echo", "return", "exit",
    ];
    const BASH_CMDS: &[&str] = &[
        "cargo",
        "rustc",
        "rustup",
        "clang++",
        "go",
        "docker",
        "git",
        "node",
        "npm",
        "curl",
        "openssl",
        "caddy",
        "nginx",
        "reverse_proxy",
        "cs-server",
        "cs-client",
        "cs-relay",
        "wasm-bindgen",
    ];

    for (line_idx, line) in code.split('\n').enumerate() {
        if line_idx > 0 {
            out.push('\n');
        }
        let bytes = line.as_bytes();
        let mut i = 0usize;
        let mut cmd_pos = true;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b' ' || b == b'\t' || b == b'\r' {
                out.push(b as char);
                i += 1;
                continue;
            }
            if b == b'#' {
                push_tok(out, Tok::Cmt, &line[i..]);
                break;
            }
            if b == b'"' || b == b'\'' {
                let end = scan_quoted(bytes, i, b);
                push_tok(out, Tok::Str, &line[i..end]);
                i = end;
                cmd_pos = false;
                continue;
            }
            if b == b'$' {
                let mut j = i + 1;
                if j < bytes.len() && bytes[j] == b'{' {
                    while j < bytes.len() && bytes[j] != b'}' {
                        j += 1;
                    }
                    if j < bytes.len() {
                        j += 1;
                    }
                } else {
                    while j < bytes.len() && is_ident_cont(bytes[j]) {
                        j += 1;
                    }
                }
                push_tok(out, Tok::Var, &line[i..j]);
                i = j;
                cmd_pos = false;
                continue;
            }
            if b == b'\\' && i + 1 == bytes.len() {
                push_tok(out, Tok::Op, "\\");
                i += 1;
                continue;
            }
            if matches!(b, b'|' | b'&' | b';' | b'>' | b'<') {
                let end = if i + 1 < bytes.len() && bytes[i + 1] == b {
                    i + 2
                } else {
                    i + 1
                };
                push_tok(out, Tok::Op, &line[i..end]);
                i = end;
                cmd_pos = true;
                continue;
            }
            // CLI flags (`--port`, `-p`, `-O2`, `-Wl,--no-entry`)
            if b == b'-' && i + 1 < bytes.len() && !bytes[i + 1].is_ascii_whitespace() {
                let mut j = i + 1;
                while j < bytes.len()
                    && !bytes[j].is_ascii_whitespace()
                    && !matches!(bytes[j], b'=' | b';' | b'|' | b'&')
                {
                    j += 1;
                }
                push_tok(out, Tok::Mac, &line[i..j]);
                i = j;
                cmd_pos = false;
                continue;
            }
            if b.is_ascii_digit() {
                let mut j = i;
                while j < bytes.len()
                    && (bytes[j].is_ascii_digit() || matches!(bytes[j], b'.' | b':' | b'/'))
                {
                    j += 1;
                }
                let word = &line[i..j];
                if word.chars().all(|c| c.is_ascii_digit() || c == '.') {
                    push_tok(out, Tok::Num, word);
                } else {
                    push_tok(out, Tok::Var, word);
                }
                i = j;
                cmd_pos = false;
                continue;
            }
            // Regular shell word
            let mut j = i;
            while j < bytes.len()
                && !bytes[j].is_ascii_whitespace()
                && !matches!(
                    bytes[j],
                    b'"' | b'\'' | b'|' | b'&' | b';' | b'>' | b'<' | b'#'
                )
            {
                j += 1;
            }
            let word = &line[i..j];
            if let Some(eq) = word.find('=') {
                let lhs = &word[..eq];
                let rhs = &word[eq + 1..];
                if !lhs.is_empty() && lhs.bytes().all(is_ident_cont) {
                    push_tok(out, Tok::Var, lhs);
                    push_tok(out, Tok::Op, "=");
                    if !rhs.is_empty() {
                        push_tok(out, Tok::Str, rhs);
                    }
                    i = j;
                    continue;
                }
            }
            let base = word.rsplit('/').next().unwrap_or(word);
            let tok = if BASH_KW.contains(&word) {
                cmd_pos = word == "export";
                Tok::Kw
            } else if cmd_pos || BASH_CMDS.contains(&base) {
                cmd_pos = false;
                Tok::Fn
            } else {
                Tok::Var
            };
            push_tok(out, tok, word);
            i = j;
        }
    }
}

// ---------------------------------------------------------------------------
// GoldSrc Console / CFG lexer
// ---------------------------------------------------------------------------

fn lex_cfg(code: &str, out: &mut String) {
    const CFG_CMDS: &[&str] = &[
        "bind",
        "unbind",
        "unbindall",
        "alias",
        "exec",
        "echo",
        "wait",
        "setinfo",
        "connect",
        "disconnect",
        "retry",
        "map",
        "changelevel",
        "quit",
        "exit",
        "toggleconsole",
        "status",
        "rcon",
        "playdemo",
        "record",
        "stop",
        "viewdemo",
        "writecfg",
        "mod_list",
        "mod_stats",
        "mod_reload",
        "mod_pause",
        "mod_resume",
        "amx_kick",
        "amx_ban",
        "amx_map",
        "amx_cvar",
        "say",
        "say_team",
        "autobuy",
        "rebuy",
        "cl_setautobuy",
        "cl_setrebuy",
        "buy",
        "buyequip",
        "drop",
        "lastinv",
        "invnext",
        "invprev",
        "menuselect",
        "jointeam",
        "joinclass",
        "bot_add",
        "bot_add_t",
        "bot_add_ct",
        "bot_kick",
        "bot_kill",
    ];

    for (line_idx, line) in code.split('\n').enumerate() {
        if line_idx > 0 {
            out.push('\n');
        }
        let bytes = line.as_bytes();
        let mut i = 0usize;
        let mut first_word = true;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b' ' || b == b'\t' || b == b'\r' {
                out.push(b as char);
                i += 1;
                continue;
            }
            if (b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/') || b == b'#' {
                push_tok(out, Tok::Cmt, &line[i..]);
                break;
            }
            if b == b'"' {
                let end = scan_quoted(bytes, i, b'"');
                push_tok(out, Tok::Str, &line[i..end]);
                i = end;
                first_word = false;
                continue;
            }
            if b == b';' {
                push_tok(out, Tok::Op, ";");
                i += 1;
                first_word = true;
                continue;
            }
            if (b == b'+' || b == b'-') && i + 1 < bytes.len() && bytes[i + 1].is_ascii_alphabetic()
            {
                let mut j = i + 1;
                while j < bytes.len() && is_ident_cont(bytes[j]) {
                    j += 1;
                }
                push_tok(out, Tok::Mac, &line[i..j]);
                i = j;
                first_word = false;
                continue;
            }
            if b.is_ascii_digit()
                || (b == b'-' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
            {
                let start = i;
                if b == b'-' {
                    i += 1;
                }
                let end = scan_number(bytes, i);
                push_tok(out, Tok::Num, &line[start..end]);
                i = end;
                first_word = false;
                continue;
            }
            let mut j = i;
            while j < bytes.len()
                && !bytes[j].is_ascii_whitespace()
                && !matches!(bytes[j], b'"' | b';')
            {
                if bytes[j] == b'/' && j + 1 < bytes.len() && bytes[j + 1] == b'/' {
                    break;
                }
                j += 1;
            }
            if j == i {
                let ch = line[i..].chars().next().unwrap();
                push_escaped(out, &line[i..i + ch.len_utf8()]);
                i += ch.len_utf8();
                continue;
            }
            let word = &line[i..j];
            let lower = word.to_ascii_lowercase();
            let tok = if CFG_CMDS.contains(&lower.as_str()) {
                Tok::Kw
            } else if first_word
                && (lower.starts_with("sv_")
                    || lower.starts_with("mp_")
                    || lower.starts_with("cl_")
                    || lower.starts_with("gl_")
                    || lower.starts_with("r_")
                    || lower.starts_with("hud_")
                    || lower.starts_with("con_")
                    || lower.starts_with("bot_")
                    || lower.starts_with("m_")
                    || lower.starts_with("s_")
                    || lower.starts_with("snd_")
                    || lower.starts_with("voice_")
                    || lower.starts_with("net_")
                    || lower.starts_with("amx_")
                    || lower.starts_with("mod_")
                    || lower == "developer"
                    || lower == "fps_max"
                    || lower == "sensitivity"
                    || lower == "rate"
                    || lower == "volume"
                    || lower == "gamma"
                    || lower == "brightness")
            {
                Tok::Fn
            } else if first_word {
                Tok::Kw
            } else {
                Tok::Var
            };
            push_tok(out, tok, word);
            i = j;
            first_word = false;
        }
    }
}

/// Shared lightweight deterministic 9-language JS tokenizer (`window.Cs16Highlight`) embedded into
/// `docs.js` (for live VFX/HUD/Menu Designer and AMXX `.sma` converter) AND `mods.js` (for the
/// `/mods/` tabbed source viewer).
pub(crate) const HIGHLIGHTER_JS: &str = r##"(function (global) {
  "use strict";

  function escapeHtml(raw) {
    return String(raw || "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  function span(cls, text) {
    return text ? '<span class="' + cls + '">' + escapeHtml(text) + "</span>" : "";
  }

  function normalizeLang(lang) {
    const k = String(lang || "cfg").trim().toLowerCase();
    if (k === "py" || k === "python" || k === "python3" || k === "pyi") return "py";
    if (k === "rs" || k === "rust") return "rust";
    if (k === "cpp" || k === "c++" || k === "cxx" || k === "hpp" || k === "h" || k === "c") return "cpp";
    if (k === "go" || k === "golang") return "go";
    if (k === "pawn" || k === "sma" || k === "amxx" || k === "inc") return "pawn";
    if (k === "toml") return "toml";
    if (k === "bash" || k === "sh" || k === "shell" || k === "zsh") return "bash";
    if (k === "json") return "json";
    return "cfg";
  }

  function detectLangFromPath(filePath) {
    const ext = String(filePath || "").split(".").pop().toLowerCase();
    return normalizeLang(ext);
  }

  const KW = {
    py: new Set(["and","as","assert","async","await","break","class","continue","def","del","elif","else","except","False","finally","for","from","global","if","import","in","is","lambda","None","nonlocal","not","or","pass","raise","return","True","try","while","with","yield"]),
    rust: new Set(["as","async","await","break","const","continue","crate","dyn","else","enum","extern","false","fn","for","if","impl","in","let","loop","match","mod","move","mut","pub","ref","return","self","Self","static","struct","super","trait","true","type","unsafe","use","where","while"]),
    cpp: new Set(["auto","bool","break","case","catch","class","const","constexpr","continue","default","delete","do","else","enum","extern","false","for","if","inline","namespace","new","noexcept","nullptr","operator","override","private","protected","public","return","sizeof","static","static_cast","struct","switch","template","this","true","try","typedef","typename","using","virtual","void","while"]),
    go: new Set(["break","case","chan","const","continue","default","defer","else","fallthrough","false","for","func","go","goto","if","import","interface","iota","map","nil","package","range","return","select","struct","switch","true","type","var"]),
    pawn: new Set(["public","stock","forward","native","new","static","const","enum","if","else","for","while","do","switch","case","default","return","break","continue","sizeof","true","false"]),
    bash: new Set(["if","then","else","elif","fi","for","in","do","done","while","case","esac","export","local","set","cd","echo","return","exit"]),
    cfg: new Set(["bind","unbind","unbindall","alias","exec","echo","wait","setinfo","connect","disconnect","map","changelevel","toggleconsole","status","rcon","playdemo","record","stop","writecfg","mod_list","mod_stats","mod_reload","mod_pause","say","say_team","autobuy","rebuy","cl_setautobuy","cl_setrebuy","drop","bot_add","bot_kick"]),
  };

  const TY = {
    py: new Set(["int","float","str","bool","list","dict","set","tuple","Optional","Union","Any","Player","Entity","Menu","CustomWeapon","WeaponId","Armor","Team","Color","HookAction","HookPhase","HookId","RenderFx","RenderMode"]),
    rust: new Set(["bool","char","f32","f64","i8","i16","i32","i64","isize","str","u8","u16","u32","u64","usize","Option","Some","None","Result","Ok","Err","String","Vec","HostBridge","MockHostBridge","Player","HookId","HookPhase","HookAction","ArmorKind","TeamKind","AdminFlags","CustomWeaponBuilder","PaginatedMenu","HudMessageSpec","DhudMessageSpec","VfxOp"]),
    cpp: new Set(["char","double","float","int","long","short","int32_t","uint8_t","uint16_t","uint32_t","size_t","cs16","Player","Vec3","Color","Menu","HookId","HookPhase","HookAction","ArmorKind","Team","StrView"]),
    go: new Set(["any","bool","byte","error","float32","float64","int","int32","int64","string","uint8","uint16","uint32","cs16mod","Player","Color","Vec3","HookAction","KilledEvent","Menu"]),
    pawn: new Set(["Float","bool","PLUGIN_CONTINUE","PLUGIN_HANDLED","HAM_IGNORED","HAM_HANDLED","HAM_OVERRIDE","HAM_SUPERCEDE","ADMIN_LEVEL_H","ADMIN_SLAY","ADMIN_KICK","CS_ARMOR_VESTHELM"]),
  };

  function isPascal(w) {
    return /^[A-Z][A-Za-z0-9_]*[a-z][A-Za-z0-9_]*$/.test(w);
  }

  function highlightLineToml(line) {
    const lead = line.match(/^\s*/)[0];
    const t = line.slice(lead.length);
    if (!t) return lead;
    if (t.startsWith("#")) return lead + span("tok-cmt", t);
    if (t.startsWith("[")) {
      const cPos = t.indexOf(" #");
      return cPos >= 0
        ? lead + span("tok-ty", t.slice(0, cPos)) + span("tok-cmt", t.slice(cPos))
        : lead + span("tok-ty", t);
    }
    const eq = t.indexOf("=");
    if (eq > 0) {
      const k = t.slice(0, eq).trimEnd();
      const pad = t.slice(k.length, eq);
      const rest = t.slice(eq + 1);
      let inStr = false, cPos = -1;
      for (let i = 0; i < rest.length; i++) {
        if (rest[i] === '"' && rest[i - 1] !== "\\") inStr = !inStr;
        else if (!inStr && rest[i] === "#") { cPos = i; break; }
      }
      const valHtml = cPos >= 0
        ? highlightCode(rest.slice(0, cPos), "json") + span("tok-cmt", rest.slice(cPos))
        : highlightCode(rest, "json");
      return lead + span("tok-var", k) + pad + span("tok-op", "=") + valHtml;
    }
    return lead + highlightCode(t, "json");
  }

  function highlightLineCfg(line) {
    let out = "";
    let i = 0;
    let first = true;
    while (i < line.length) {
      const ch = line[i];
      if (ch === " " || ch === "\t") { out += ch; i++; continue; }
      if ((ch === "/" && line[i + 1] === "/") || ch === "#") { out += span("tok-cmt", line.slice(i)); break; }
      if (ch === '"') {
        let j = i + 1;
        while (j < line.length && line[j] !== '"') { if (line[j] === "\\") j++; j++; }
        out += span("tok-str", line.slice(i, Math.min(line.length, j + 1)));
        i = j + 1; first = false; continue;
      }
      if (ch === ";") { out += span("tok-op", ";"); i++; first = true; continue; }
      if ((ch === "+" || ch === "-") && /[A-Za-z]/.test(line[i + 1] || "")) {
        let j = i + 1;
        while (j < line.length && /[A-Za-z0-9_]/.test(line[j])) j++;
        out += span("tok-mac", line.slice(i, j));
        i = j; first = false; continue;
      }
      if (/[0-9]/.test(ch) || (ch === "-" && /[0-9]/.test(line[i + 1] || ""))) {
        let j = i + 1;
        while (j < line.length && /[0-9._]/.test(line[j])) j++;
        out += span("tok-num", line.slice(i, j));
        i = j; first = false; continue;
      }
      let j = i;
      while (j < line.length && !/[\s";]/.test(line[j]) && !(line[j] === "/" && line[j + 1] === "/")) j++;
      const w = line.slice(i, j);
      const low = w.toLowerCase();
      if (KW.cfg.has(low)) out += span("tok-kw", w);
      else if (first && /^(sv_|mp_|cl_|gl_|r_|hud_|con_|bot_|m_|s_|snd_|voice_|net_|amx_|mod_|developer$|fps_max$|sensitivity$|rate$|volume$)/.test(low)) out += span("tok-fn", w);
      else out += span(first ? "tok-kw" : "tok-var", w);
      i = j; first = false;
    }
    return out;
  }

  function highlightLineBash(line) {
    let out = "";
    let i = 0;
    let cmdPos = true;
    while (i < line.length) {
      const ch = line[i];
      if (ch === " " || ch === "\t") { out += ch; i++; continue; }
      if (ch === "#") { out += span("tok-cmt", line.slice(i)); break; }
      if (ch === '"' || ch === "'") {
        let j = i + 1;
        while (j < line.length && line[j] !== ch) { if (ch === '"' && line[j] === "\\") j++; j++; }
        const end = j < line.length ? j + 1 : j;
        out += span("tok-str", line.slice(i, end));
        i = end; cmdPos = false; continue;
      }
      if (ch === "$") {
        let j = i + 1;
        if (line[j] === "{") { while (j < line.length && line[j] !== "}") j++; j++; }
        else { while (j < line.length && /[A-Za-z0-9_]/.test(line[j])) j++; }
        out += span("tok-var", line.slice(i, j));
        i = j; cmdPos = false; continue;
      }
      if ("|&;><".includes(ch)) {
        const end = line[i + 1] === ch ? i + 2 : i + 1;
        out += span("tok-op", line.slice(i, end));
        i = end; cmdPos = true; continue;
      }
      if (ch === "-" && line[i + 1] && !/\s/.test(line[i + 1])) {
        let j = i + 1;
        while (j < line.length && !/[\s=|&;]/.test(line[j])) j++;
        out += span("tok-mac", line.slice(i, j));
        i = j; cmdPos = false; continue;
      }
      let j = i;
      while (j < line.length && !/[\s"'|&;><#]/.test(line[j])) j++;
      const w = line.slice(i, j);
      if (KW.bash.has(w)) { out += span("tok-kw", w); cmdPos = w === "export"; }
      else if (/^\d+(?:\.\d+)?$/.test(w)) { out += span("tok-num", w); cmdPos = false; }
      else if (cmdPos) { out += span("tok-fn", w); cmdPos = false; }
      else { out += span("tok-var", w); }
      i = j;
    }
    return out;
  }

  function highlightCode(raw, langTag) {
    const src = String(raw || "");
    const lang = normalizeLang(langTag);
    if (lang === "toml") return src.split(/\r?\n/).map(highlightLineToml).join("\n");
    if (lang === "cfg") return src.split(/\r?\n/).map(highlightLineCfg).join("\n");
    if (lang === "bash") return src.split(/\r?\n/).map(highlightLineBash).join("\n");

    const kwSet = KW[lang] || new Set();
    const tySet = TY[lang] || new Set();
    let out = "";
    let i = 0;
    let lineStart = true;

    while (i < src.length) {
      const ch = src[i];
      if (ch === "\n") { out += "\n"; i++; lineStart = true; continue; }
      if (ch === "\r" || ch === " " || ch === "\t") { out += ch; i++; continue; }

      // Comments
      if (lang === "py" && ch === "#") {
        let end = src.indexOf("\n", i); if (end < 0) end = src.length;
        out += span("tok-cmt", src.slice(i, end)); i = end; lineStart = false; continue;
      }
      if (lang !== "py" && lang !== "json" && ch === "/" && src[i + 1] === "/") {
        let end = src.indexOf("\n", i); if (end < 0) end = src.length;
        const sl = src.slice(i, end);
        out += span(lang === "go" && sl.startsWith("//go:") ? "tok-mac" : "tok-cmt", sl);
        i = end; lineStart = false; continue;
      }
      if (lang !== "py" && lang !== "json" && ch === "/" && src[i + 1] === "*") {
        let end = src.indexOf("*/", i + 2); end = end < 0 ? src.length : end + 2;
        out += span("tok-cmt", src.slice(i, end)); i = end; lineStart = false; continue;
      }

      // Decorators, Rust attributes, C++/Pawn preprocessor
      if (lang === "py" && ch === "@" && lineStart) {
        let j = i + 1; while (j < src.length && /[A-Za-z0-9_.]/.test(src[j])) j++;
        out += span("tok-mac", src.slice(i, j)); i = j; lineStart = false; continue;
      }
      if (lang === "rust" && ch === "#" && (src[i + 1] === "[" || (src[i + 1] === "!" && src[i + 2] === "["))) {
        let j = i + 1, d = 0;
        while (j < src.length) {
          if (src[j] === "[") d++;
          else if (src[j] === "]") { d--; if (d === 0) { j++; break; } }
          else if (src[j] === "\n") break;
          j++;
        }
        out += span("tok-mac", src.slice(i, j)); i = j; lineStart = false; continue;
      }
      if ((lang === "cpp" || lang === "pawn") && ch === "#" && lineStart) {
        let j = i + 1; while (j < src.length && /[A-Za-z0-9_]/.test(src[j])) j++;
        const dir = src.slice(i, j);
        out += span("tok-mac", dir); i = j; lineStart = false;
        if (dir === "#include") {
          while (i < src.length && (src[i] === " " || src[i] === "\t")) { out += src[i++]; }
          if (src[i] === "<") {
            let nl = src.indexOf("\n", i);
            let e = src.indexOf(">", i);
            if (e < 0 || (nl >= 0 && e > nl)) e = nl >= 0 ? nl - 1 : src.length - 1;
            out += span("tok-str", src.slice(i, e + 1)); i = e + 1;
          }
        }
        continue;
      }
      lineStart = false;

      // Python triple-quoted strings (optional f/r/b/u prefix)
      if (lang === "py") {
        let pLen = 0;
        if (/[fFrRbBuU]/.test(ch)) {
          pLen = 1;
          if (/[fFrRbBuU]/.test(src[i + 1] || "")) pLen = 2;
        }
        const q0 = src[i + pLen];
        if ((q0 === '"' || q0 === "'") && src[i + pLen + 1] === q0 && src[i + pLen + 2] === q0) {
          const delim = q0 + q0 + q0;
          let j = i + pLen + 3;
          while (j < src.length) {
            if (src[j] === "\\") { j += 2; continue; }
            if (src.slice(j, j + 3) === delim) { j += 3; break; }
            j++;
          }
          out += span("tok-str", src.slice(i, j));
          i = j; continue;
        }
        if (pLen > 0 && (q0 === '"' || q0 === "'")) {
          let j = i + pLen + 1;
          while (j < src.length && src[j] !== q0 && src[j] !== "\n") { if (src[j] === "\\") j++; j++; }
          const end = (j < src.length && src[j] === q0) ? j + 1 : j;
          out += span("tok-str", src.slice(i, end)); i = end; continue;
        }
      }
      // Rust lifetimes ('a, 'static) vs character literals ('x', '\n')
      if (lang === "rust" && ch === "'") {
        if (src[i + 1] === "\\" || src[i + 2] === "'") {
          let j = i + 1;
          while (j < src.length && src[j] !== "'" && src[j] !== "\n") { if (src[j] === "\\") j++; j++; }
          const end = (j < src.length && src[j] === "'") ? j + 1 : j;
          out += span("tok-str", src.slice(i, end)); i = end; continue;
        }
        let j = i + 1;
        while (j < src.length && /[A-Za-z0-9_]/.test(src[j])) j++;
        out += span("tok-ty", src.slice(i, j)); i = j; continue;
      }
      if (ch === '"' || (lang === "go" && ch === "`") || (ch === "'" && lang !== "json")) {
        let j = i + 1;
        while (j < src.length && src[j] !== ch && (ch === "`" || src[j] !== "\n")) {
          if (src[j] === "\\" && ch !== "`") j++;
          j++;
        }
        const end = (j < src.length && src[j] === ch) ? j + 1 : j;
        const lit = src.slice(i, end);
        if (lang === "json") {
          let k = end; while (k < src.length && (src[k] === " " || src[k] === "\t")) k++;
          out += span(src[k] === ":" ? "tok-var" : "tok-str", lit);
        } else {
          out += span("tok-str", lit);
        }
        i = end; continue;
      }

      // Numbers
      if (/[0-9]/.test(ch) || (lang === "json" && ch === "-" && /[0-9]/.test(src[i + 1] || ""))) {
        let j = i + 1;
        if (ch === "0" && (src[j] === "x" || src[j] === "X")) {
          j++; while (j < src.length && /[0-9A-Fa-f_]/.test(src[j])) j++;
        } else {
          while (j < src.length && /[0-9._]/.test(src[j])) j++;
          if (src[j] === "f" || src[j] === "F") j++;
        }
        out += span("tok-num", src.slice(i, j)); i = j; continue;
      }

      // Identifiers
      if (/[A-Za-z_]/.test(ch)) {
        let j = i + 1;
        while (j < src.length && /[A-Za-z0-9_]/.test(src[j])) j++;
        if (lang === "rust" && src[j] === "!") {
          out += span("tok-mac", src.slice(i, j + 1)); i = j + 1; continue;
        }
        const word = src.slice(i, j);
        let k = j; while (k < src.length && (src[k] === " " || src[k] === "\t")) k++;
        if (lang === "json" && (word === "true" || word === "false" || word === "null")) {
          out += span("tok-kw", word);
        } else if (kwSet.has(word)) {
          out += span("tok-kw", word);
        } else if (lang === "cpp" && word.startsWith("CS16_")) {
          out += span("tok-mac", word);
        } else if (tySet.has(word) || isPascal(word)) {
          out += span("tok-ty", word);
        } else if (src[k] === "(") {
          out += span("tok-fn", word);
        } else {
          out += span("tok-var", word);
        }
        i = j; continue;
      }

      // Operators
      if ("+-*/%=!<>|&^~:?,".includes(ch)) {
        const two = src.slice(i, i + 2);
        const len = ["->","=>","::",":=","==","!=","<=",">=","&&","||","<<",">>","+=","-=","++","--"].includes(two) ? 2 : 1;
        out += span("tok-op", src.slice(i, i + len)); i += len; continue;
      }

      out += escapeHtml(ch);
      i++;
    }
    return out;
  }

  global.Cs16Highlight = {
    highlightCode: highlightCode,
    detectLangFromPath: detectLangFromPath,
    escapeHtml: escapeHtml,
  };
})(typeof window !== "undefined" ? window : globalThis);
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_all_nine_languages_with_semantic_tokens() {
        let samples: &[(Lang, &str, &[&str])] = &[
            (
                Lang::Python,
                "@mod.hook(\"player_spawn\")\ndef on_spawn(ev):\n    # heal\n    ev.player.set_health(100.0)\n    return HookAction.CONTINUE",
                &[
                    "tok-mac", "tok-kw", "tok-fn", "tok-cmt", "tok-num", "tok-ty", "tok-str",
                ],
            ),
            (
                Lang::Rust,
                "#[cs_mod_hook(PlayerSpawn, post)]\npub fn on_spawn(host: &mut impl HostBridge) -> HookAction {\n    let hp = 100.0;\n    host.print_all(&format!(\"{hp}\"));\n    HookAction::Continue\n}",
                &[
                    "tok-mac", "tok-kw", "tok-fn", "tok-ty", "tok-num", "tok-str", "tok-op",
                ],
            ),
            (
                Lang::Cpp,
                "#include <vector>\nCS16_ON_HOOK(cs16::HookId::PlayerSpawn, cs16::HookPhase::Post, fn) {\n    // C++20 template\n    int32_t x = 42;\n    return cs16::HookAction::Continue;\n}",
                &[
                    "tok-mac", "tok-str", "tok-cmt", "tok-ty", "tok-num", "tok-kw",
                ],
            ),
            (
                Lang::Go,
                "//go:build wasm\npackage main\nfunc main() {\n    msg := \"hello\"\n    _ = len(msg) + 1\n}",
                &[
                    "tok-mac", "tok-kw", "tok-fn", "tok-str", "tok-num", "tok-op",
                ],
            ),
            (
                Lang::Pawn,
                "#include <amxmodx>\npublic fw_Spawn(id) {\n    // Pawn 3.2\n    set_user_health(id, 115);\n    return PLUGIN_HANDLED;\n}",
                &[
                    "tok-mac", "tok-str", "tok-kw", "tok-fn", "tok-cmt", "tok-num", "tok-ty",
                ],
            ),
            (
                Lang::Toml,
                "# config\n[mod]\nid = \"vip\"\napi_version = 2\nenabled = true",
                &[
                    "tok-cmt", "tok-ty", "tok-var", "tok-op", "tok-str", "tok-num", "tok-kw",
                ],
            ),
            (
                Lang::Bash,
                "# launch\nexport CS16_MAP=de_dust2\ncargo run --release -p cs-server -- --port 27015",
                &[
                    "tok-cmt", "tok-kw", "tok-var", "tok-fn", "tok-mac", "tok-num",
                ],
            ),
            (
                Lang::Json,
                "{\"map\": \"de_dust2\", \"tickrate\": 100, \"rtx\": false}",
                &["tok-var", "tok-str", "tok-num", "tok-kw", "tok-op"],
            ),
            (
                Lang::Cfg,
                "// autoexec\nbind \"w\" \"+forward\"\nsv_airaccelerate 10; r_fsr 0\n+attack",
                &[
                    "tok-cmt", "tok-kw", "tok-str", "tok-fn", "tok-num", "tok-op", "tok-mac",
                ],
            ),
        ];

        for (lang, src, expected_classes) in samples {
            let html = highlight(*lang, src);
            for cls in *expected_classes {
                assert!(
                    html.contains(&format!("class=\"{cls}\"")),
                    "lang {lang:?} missing expected token class {cls} in:\n{html}"
                );
            }
        }
    }

    #[test]
    fn strictly_escapes_html_metacharacters_across_all_languages() {
        let evil = "#include <script>alert(\"x\")</script>\nlet a = b < c && d > e & f;";
        for lang in [
            Lang::Python,
            Lang::Rust,
            Lang::Cpp,
            Lang::Go,
            Lang::Pawn,
            Lang::Toml,
            Lang::Bash,
            Lang::Json,
            Lang::Cfg,
        ] {
            let html = highlight(lang, evil);
            assert!(
                !html.contains("<script>"),
                "unescaped <script> leaked for {lang:?}: {html}"
            );
            assert!(
                html.contains("&lt;")
                    && html.contains("&gt;")
                    && html.contains("&amp;")
                    && html.contains("&quot;"),
                "expected escaped HTML entities for {lang:?}: {html}"
            );
            let opens = html.matches("<span class=\"tok-").count();
            let closes = html.matches("</span>").count();
            assert_eq!(opens, closes, "unbalanced span tags for {lang:?}: {html}");
            // Verify zero stray `<` or `>` remain once semantic spans are removed.
            let mut stripped = html.replace("</span>", "");
            for cls in ["kw", "ty", "fn", "str", "num", "cmt", "mac", "op", "var"] {
                stripped = stripped.replace(&format!("<span class=\"tok-{cls}\">"), "");
            }
            assert!(
                !stripped.contains('<') && !stripped.contains('>'),
                "raw unescaped angle bracket leaked for {lang:?}: {stripped}"
            );
        }
    }
}
