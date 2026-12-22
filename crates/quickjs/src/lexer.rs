//! Lexical analysis (mirrors quickjs.c's js_parse_token loop).

use crate::error::JsError;
use crate::value::JsString;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(String),
    Keyword(Kw),
    Punct(&'static str),
    Num(f64),
    Str(JsString),
    Regex { pattern: String, flags: String },
    /// `...` rest/spread
    Ellipsis,
    /// `#name` private class member / private field access
    Hash(String),
    /// Template parts. Head: `` `abc${ ``, NoSub: `` `abc` `` (done),
    /// Middle: `` }def${ ``, Tail: `` }def` `` (done).
    TemplateHead(JsString),
    TemplateNoSub(JsString),
    TemplateMiddle(JsString),
    TemplateTail(JsString),
    Eof,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kw {
    Var,
    Let,
    Const,
    Function,
    Return,
    If,
    Else,
    Do,
    While,
    For,
    In,
    Of, // contextual, but tokenizing as keyword when parser expects
    Break,
    Continue,
    Switch,
    Case,
    Default,
    Throw,
    Try,
    Catch,
    Finally,
    Class,
    Extends,
    Super,
    New,
    Delete,
    Typeof,
    Void,
    Instanceof,
    This,
    Null,
    True,
    False,
    With,
    Debugger,
    Yield,   // contextual
    Async,   // contextual
    Await,   // contextual
    Static,  // contextual
    Get,     // contextual
    Set,     // contextual
    Import,
    Export,
}

pub fn keyword(name: &str) -> Option<Kw> {
    Some(match name {
        "var" => Kw::Var,
        "let" => Kw::Let,
        "const" => Kw::Const,
        "function" => Kw::Function,
        "return" => Kw::Return,
        "if" => Kw::If,
        "else" => Kw::Else,
        "do" => Kw::Do,
        "while" => Kw::While,
        "for" => Kw::For,
        "in" => Kw::In,
        "of" => Kw::Of,
        "break" => Kw::Break,
        "continue" => Kw::Continue,
        "switch" => Kw::Switch,
        "case" => Kw::Case,
        "default" => Kw::Default,
        "throw" => Kw::Throw,
        "try" => Kw::Try,
        "catch" => Kw::Catch,
        "finally" => Kw::Finally,
        "class" => Kw::Class,
        "extends" => Kw::Extends,
        "super" => Kw::Super,
        "new" => Kw::New,
        "delete" => Kw::Delete,
        "typeof" => Kw::Typeof,
        "void" => Kw::Void,
        "instanceof" => Kw::Instanceof,
        "this" => Kw::This,
        "null" => Kw::Null,
        "true" => Kw::True,
        "false" => Kw::False,
        "with" => Kw::With,
        "debugger" => Kw::Debugger,
        "yield" => Kw::Yield,
        "async" => Kw::Async,
        "await" => Kw::Await,
        "static" => Kw::Static,
        "get" => Kw::Get,
        "set" => Kw::Set,
        "import" => Kw::Import,
        "export" => Kw::Export,
        _ => return None,
    })
}

impl Kw {
    /// Reserved words that can never be identifiers.
    pub fn is_reserved(self) -> bool {
        !matches!(
            self,
            Kw::Of | Kw::Yield | Kw::Async | Kw::Await | Kw::Static | Kw::Get | Kw::Set | Kw::Let
        )
    }
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub had_newline: bool,
    pub line: u32,
}

/// Lexer control flags, set by the parser per expression context.
#[derive(Clone, Copy, Default)]
pub struct LexFlags {
    pub in_async: bool,
    pub in_generator: bool,
}

pub struct Lexer {
    chars: Vec<char>,
    pos: usize,
    line: u32,
    /// True when the previous token was followed by a newline.
    had_newline: bool,
    /// True when a regex literal may start at the current position.
    prev_can_be_regex_end: bool,
    pub flags: LexFlags,
}

/// Opaque save point for backtracking (arrow-function lookahead etc.).
#[derive(Clone)]
pub struct Checkpoint {
    pos: usize,
    line: u32,
    had_newline: bool,
    can_regex: bool,
    flags: LexFlags,
}

impl Lexer {
    pub fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            pos: self.pos,
            line: self.line,
            had_newline: self.had_newline,
            can_regex: self.prev_can_be_regex_end,
            flags: self.flags,
        }
    }

    pub fn restore(&mut self, cp: Checkpoint) {
        self.pos = cp.pos;
        self.line = cp.line;
        self.had_newline = cp.had_newline;
        self.prev_can_be_regex_end = cp.can_regex;
        self.flags = cp.flags;
    }

    pub fn new(source: &str) -> Lexer {
        Lexer {
            chars: source.chars().collect(),
            pos: 0,
            line: 1,
            had_newline: false,
            prev_can_be_regex_end: false,
            flags: LexFlags::default(),
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek2(&self) -> Option<char> {
        self.chars.get(self.pos + 1).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek();
        if let Some(c) = c {
            if c == '\n' {
                self.line += 1;
                self.had_newline = true;
            }
            self.pos += 1;
        }
        c
    }

    /// After a `}` that closes `${`, re-lex the rest as template middle/tail.
    pub fn resume_template(&mut self) -> Result<Token, JsError> {
        let tok = self.lex_template_part(true)?;
        Ok(Token {
            tok,
            had_newline: false,
            line: self.line,
        })
    }

    pub fn next_token(&mut self) -> Result<Token, JsError> {
        // skip whitespace & comments
        loop {
            match self.peek() {
                Some(c) if c.is_whitespace() => {
                    self.bump();
                }
                Some('/') if self.peek2() == Some('/') => {
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.bump();
                    }
                }
                Some('/') if self.peek2() == Some('*') => {
                    self.bump();
                    self.bump();
                    loop {
                        match self.peek() {
                            None => {
                                return Err(JsError::syntax("unterminated comment"));
                            }
                            Some('*') if self.peek2() == Some('/') => {
                                self.bump();
                                self.bump();
                                break;
                            }
                            _ => {
                                self.bump();
                            }
                        }
                    }
                }
                Some('<') if self.starts_with("<!--") => {
                    // HTML comment open (legacy): treat as line comment
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.bump();
                    }
                }
                Some('-') if self.prev_can_be_regex_end && self.starts_with("-->") => {
                    // HTML comment close as line comment
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.bump();
                    }
                }
                _ => break,
            }
        }

        let start_newline = self.had_newline;
        let line = self.line;
        self.had_newline = false;

        let c = match self.peek() {
            None => {
                return Ok(Token {
                    tok: Tok::Eof,
                    had_newline: start_newline,
                    line,
                })
            }
            Some(c) => c,
        };

        let result = self.lex_token(c, start_newline, line)?;
        // update regex-ambiguity state for the NEXT token: true when the
        // previous token can END an expression (so `/` means division)
        self.prev_can_be_regex_end = match &result.tok {
            Tok::Ident(_)
            | Tok::Num(_)
            | Tok::Str(_)
            | Tok::Regex { .. }
            | Tok::TemplateHead(_)
            | Tok::TemplateNoSub(_)
            | Tok::TemplateMiddle(_)
            | Tok::TemplateTail(_)
            | Tok::Hash(_) => true,
            Tok::Keyword(k) => matches!(k, Kw::This | Kw::Null | Kw::True | Kw::False | Kw::Super),
            Tok::Punct(p) => matches!(*p, ")" | "]" | "}"),
            Tok::Ellipsis | Tok::Eof => false,
        };
        Ok(result)
    }

    fn starts_with(&self, s: &str) -> bool {
        let mut i = self.pos;
        for want in s.chars() {
            match self.chars.get(i) {
                Some(&c) if c == want => i += 1,
                _ => return false,
            }
        }
        true
    }

    fn lex_token(&mut self, c: char, had_newline: bool, line: u32) -> Result<Token, JsError> {
        let tok = match c {
            c if is_ident_start(c) => self.lex_ident(c)?,
            c if c.is_ascii_digit() => self.lex_number(c)?,
            '.' => {
                if self.peek2().map_or(false, |c| c.is_ascii_digit()) {
                    self.lex_number('.')?
                } else if self.peek2() == Some('.') && self.chars.get(self.pos + 2) == Some(&'.') {
                    self.bump();
                    self.bump();
                    self.bump();
                    Tok::Ellipsis
                } else {
                    self.bump();
                    Tok::Punct(".")
                }
            }
            '"' | '\'' => Tok::Str(self.lex_string(c)?),
            '`' => {
                self.bump();
                self.lex_template_part(false)?
            }
            '/' => {
                if self.prev_can_be_regex_end {
                    // division or /=
                    self.bump();
                    if self.peek() == Some('=') {
                        self.bump();
                        Tok::Punct("/=")
                    } else {
                        Tok::Punct("/")
                    }
                } else {
                    self.lex_regex(line)?
                }
            }
            c => self.lex_punct(c)?,
        };
        Ok(Token {
            tok,
            had_newline,
            line,
        })
    }

    fn lex_ident(&mut self, first: char) -> Result<Tok, JsError> {
        let mut s = String::new();
        s.push(first);
        self.bump();
        loop {
            match self.peek() {
                Some(c) if is_ident_part(c) => {
                    s.push(c);
                    self.bump();
                }
                Some('\\') => {
                    // \uXXXX / \u{...} escapes in identifiers
                    self.bump();
                    let ch = self.read_unicode_escape()?;
                    if !is_ident_part(ch) {
                        return Err(JsError::syntax("invalid identifier escape"));
                    }
                    s.push(ch);
                }
                _ => break,
            }
        }
        if let Some(k) = keyword(&s) {
            if s == "await" && !self.flags.in_async {
                // await allowed as identifier in non-async (sloppy)
                return Ok(Tok::Ident(s));
            }
            if s == "yield" && !self.flags.in_generator {
                return Ok(Tok::Ident(s));
            }
            Ok(Tok::Keyword(k))
        } else {
            Ok(Tok::Ident(s))
        }
    }

    /// 解析 `\uXXXX` 或 `\u{...}` 的数值（不转成 char，保留原始 code point）。
    /// 调用方决定如何解释：字符串里 surrogate 是合法 UTF-16 单元，标识符里则非法。
    fn read_unicode_escape_value(&mut self) -> Result<u32, JsError> {
        if self.peek() != Some('u') {
            return Err(JsError::syntax("expected \\u escape"));
        }
        self.bump();
        if self.peek() == Some('{') {
            self.bump();
            let mut v: u32 = 0;
            let mut n = 0;
            while let Some(c) = self.peek() {
                if c == '}' {
                    break;
                }
                let d = c.to_digit(16).ok_or_else(|| JsError::syntax("invalid unicode escape"))?;
                v = v * 16 + d;
                n += 1;
                if n > 6 || v > 0x10FFFF {
                    return Err(JsError::syntax("unicode escape out of range"));
                }
                self.bump();
            }
            if self.peek() != Some('}') || n == 0 {
                return Err(JsError::syntax("invalid \\u{} escape"));
            }
            self.bump();
            Ok(v)
        } else {
            let mut v = 0u32;
            for _ in 0..4 {
                let c = self.peek().ok_or_else(|| JsError::syntax("invalid \\u escape"))?;
                let d = c.to_digit(16).ok_or_else(|| JsError::syntax("invalid \\u escape"))?;
                v = v * 16 + d;
                self.bump();
            }
            Ok(v)
        }
    }

    /// 标识符场景：escape 必须是合法 Unicode 标量值（surrogate 非法）。
    fn read_unicode_escape(&mut self) -> Result<char, JsError> {
        let v = self.read_unicode_escape_value()?;
        char::from_u32(v).ok_or_else(|| JsError::syntax("invalid identifier code point"))
    }

    fn lex_number(&mut self, first: char) -> Result<Tok, JsError> {
        let mut s = String::new();
        if first == '.' {
            s.push('.');
            self.bump();
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() {
                    s.push(c);
                    self.bump();
                } else {
                    break;
                }
            }
        } else {
            if first == '0' {
                match self.peek2() {
                    Some('x') | Some('X') => {
                        self.bump();
                        self.bump();
                        let mut v: f64 = 0.0;
                        let mut any = false;
                        while let Some(c) = self.peek() {
                            if let Some(d) = c.to_digit(16) {
                                v = v * 16.0 + d as f64;
                                any = true;
                                self.bump();
                            } else if c == '_' {
                                self.bump();
                            } else {
                                break;
                            }
                        }
                        if !any {
                            return Err(JsError::syntax("invalid hex literal"));
                        }
                        return Ok(Tok::Num(v));
                    }
                    Some('o') | Some('O') => {
                        self.bump();
                        self.bump();
                        let mut v: f64 = 0.0;
                        let mut any = false;
                        while let Some(c) = self.peek() {
                            if let Some(d) = c.to_digit(8) {
                                v = v * 8.0 + d as f64;
                                any = true;
                                self.bump();
                            } else if c == '_' {
                                self.bump();
                            } else {
                                break;
                            }
                        }
                        if !any {
                            return Err(JsError::syntax("invalid octal literal"));
                        }
                        return Ok(Tok::Num(v));
                    }
                    Some('b') | Some('B') => {
                        self.bump();
                        self.bump();
                        let mut v: f64 = 0.0;
                        let mut any = false;
                        while let Some(c) = self.peek() {
                            if c == '0' || c == '1' {
                                v = v * 2.0 + if c == '1' { 1.0 } else { 0.0 };
                                any = true;
                                self.bump();
                            } else if c == '_' {
                                self.bump();
                            } else {
                                break;
                            }
                        }
                        if !any {
                            return Err(JsError::syntax("invalid binary literal"));
                        }
                        return Ok(Tok::Num(v));
                    }
                    _ => {}
                }
            }
            s.push(first);
            self.bump();
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() || c == '_' {
                    if c != '_' {
                        s.push(c);
                    }
                    self.bump();
                } else {
                    break;
                }
            }
            // fraction / exponent
            if self.peek() == Some('.') {
                s.push('.');
                self.bump();
                while let Some(c) = self.peek() {
                    if c.is_ascii_digit() {
                        s.push(c);
                        self.bump();
                    } else {
                        break;
                    }
                }
            }
            if matches!(self.peek(), Some('e') | Some('E')) {
                let save = self.pos;
                let s_save = s.len();
                // 关键：bump 前必须先把 'e'/'E' 写入 s，否则 `1e-15` 会
                // 变成 `1-15` 导致 parse 失败（重构版原有 bug）。
                s.push(self.peek().unwrap());
                self.bump();
                if matches!(self.peek(), Some('+') | Some('-')) {
                    s.push(self.peek().unwrap());
                    self.bump();
                }
                if self.peek().map_or(false, |c| c.is_ascii_digit()) {
                    while let Some(c) = self.peek() {
                        if c.is_ascii_digit() {
                            s.push(c);
                            self.bump();
                        } else {
                            break;
                        }
                    }
                } else {
                    // 不是真指数（如 `1efoo`）：位置与 s 都要回退
                    self.pos = save;
                    s.truncate(s_save);
                }
            }
        }
        // identifier chars may not follow a number
        if self.peek().map_or(false, is_ident_start) {
            return Err(JsError::syntax("identifier directly after number"));
        }
        let v: f64 = s.parse().map_err(|_| JsError::syntax("invalid number literal"))?;
        Ok(Tok::Num(v))
    }

    fn lex_string(&mut self, quote: char) -> Result<JsString, JsError> {
        self.bump(); // opening quote
        let mut units: Vec<u16> = Vec::new();
        loop {
            match self.bump() {
                None => return Err(JsError::syntax("unterminated string literal")),
                Some(c) if c == quote => break,
                Some('\\') => {
                    let u = self.read_string_escape()?;
                    units.extend_from_slice(&u);
                }
                Some(c) => {
                    push_char_utf16(&mut units, c);
                }
            }
        }
        Ok(JsString::from_utf16(units))
    }

    fn read_string_escape(&mut self) -> Result<Vec<u16>, JsError> {
        match self.bump() {
            None => Err(JsError::syntax("unterminated escape")),
            Some('n') => Ok(vec!['\n' as u16]),
            Some('t') => Ok(vec!['\t' as u16]),
            Some('r') => Ok(vec!['\r' as u16]),
            Some('b') => Ok(vec![0x0008]),
            Some('f') => Ok(vec![0x000C]),
            Some('v') => Ok(vec![0x000B]),
            Some('0') => {
                if self.peek().map_or(false, |c| c.is_ascii_digit()) {
                    Err(JsError::syntax("invalid escape"))
                } else {
                    Ok(vec![0])
                }
            }
            Some('x') => {
                let mut v = 0u32;
                for _ in 0..2 {
                    let c = self.peek().ok_or_else(|| JsError::syntax("invalid \\x escape"))?;
                    let d = c.to_digit(16).ok_or_else(|| JsError::syntax("invalid \\x escape"))?;
                    v = v * 16 + d;
                    self.bump();
                }
                Ok(vec![v as u16])
            }
            Some('u') => {
                self.pos -= 1; // re-use read_unicode_escape_value which expects 'u'
                let cp = self.read_unicode_escape_value()?;
                let mut v = Vec::new();
                // JS 字符串是 UTF-16 code units：surrogate 区间（0xD800..=0xDFFF）
                // 是合法单元（可成对或孤立），必须原样保留，不能像 Rust char 那样拒绝。
                if cp <= 0xFFFF {
                    v.push(cp as u16);
                } else {
                    // 大于 0xFFFF：拆成代理对（read_unicode_escape_value 已校验 <= 0x10FFFF）
                    let x = cp - 0x10000;
                    v.push((0xD800 + (x >> 10)) as u16);
                    v.push((0xDC00 + (x & 0x3FF)) as u16);
                }
                Ok(v)
            }
            Some('\n') => Ok(vec![]), // line continuation
            Some('\r') => {
                if self.peek() == Some('\n') {
                    self.bump();
                }
                Ok(vec![])
            }
            Some(c) => {
                let mut v = Vec::new();
                push_char_utf16(&mut v, c);
                Ok(v)
            }
        }
    }

    /// Lex template text after a backtick (or after `${`).
    /// `is_continuation` means we are resuming after a `}`.
    fn lex_template_part(&mut self, is_continuation: bool) -> Result<Tok, JsError> {
        let mut units: Vec<u16> = Vec::new();
        loop {
            match self.peek() {
                None => return Err(JsError::syntax("unterminated template literal")),
                Some('`') => {
                    self.bump();
                    return Ok(if is_continuation {
                        Tok::TemplateTail(JsString::from_utf16(units))
                    } else {
                        Tok::TemplateNoSub(JsString::from_utf16(units))
                    });
                }
                Some('$') if self.peek2() == Some('{') => {
                    self.bump();
                    self.bump();
                    return Ok(if is_continuation {
                        Tok::TemplateMiddle(JsString::from_utf16(units))
                    } else {
                        Tok::TemplateHead(JsString::from_utf16(units))
                    });
                }
                Some('\\') => {
                    self.bump();
                    let u = self.read_string_escape()?;
                    units.extend_from_slice(&u);
                }
                Some('\r') => {
                    // normalize CRLF to LF in templates
                    self.bump();
                    if self.peek() == Some('\n') {
                        self.bump();
                    }
                    units.push('\n' as u16);
                }
                Some(c) => {
                    self.bump();
                    push_char_utf16(&mut units, c);
                }
            }
        }
    }

    fn lex_regex(&mut self, _line: u32) -> Result<Tok, JsError> {
        self.bump(); // '/'
        let mut pattern = String::new();
        let mut in_class = false;
        loop {
            match self.bump() {
                None => return Err(JsError::syntax("unterminated regex literal")),
                Some('\\') => {
                    pattern.push('\\');
                    match self.bump() {
                        None => return Err(JsError::syntax("unterminated regex literal")),
                        Some(c) => {
                            pattern.push(c);
                            // newline in regex is an error
                            if c == '\n' {
                                return Err(JsError::syntax("newline in regex literal"));
                            }
                        }
                    }
                }
                Some('[') => {
                    in_class = true;
                    pattern.push('[');
                }
                Some(']') => {
                    in_class = false;
                    pattern.push(']');
                }
                Some('/') if !in_class => break,
                Some(c) => {
                    if c == '\n' {
                        return Err(JsError::syntax("newline in regex literal"));
                    }
                    pattern.push(c);
                }
            }
        }
        // flags
        let mut flags = String::new();
        while let Some(c) = self.peek() {
            if is_ident_part(c) {
                flags.push(c);
                self.bump();
            } else {
                break;
            }
        }
        validate_regex_flags(&flags)?;
        Ok(Tok::Regex { pattern, flags })
    }

    fn lex_punct(&mut self, c: char) -> Result<Tok, JsError> {
        // 4-char
        if let Some(p) = self.try_punct(&[">>>="]) {
            return Ok(Tok::Punct(p));
        }
        // 3-char
        if let Some(p) = self.try_punct(&["===", "!==", "**=", "<<=", ">>=", ">>>", "&&=", "||=", "??=", "..."]) {
            return Ok(Tok::Punct(p));
        }
        // 2-char
        if let Some(p) = self.try_punct(&["==", "!=", "<=", ">=", "&&", "||", "??", "?.", "++", "--", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<", ">>", "**", "=>"]) {
            return Ok(Tok::Punct(p));
        }
        // 1-char
        let p = match c {
            '+' => "+",
            '-' => "-",
            '*' => "*",
            '%' => "%",
            '&' => "&",
            '|' => "|",
            '^' => "^",
            '~' => "~",
            '!' => "!",
            '<' => "<",
            '>' => ">",
            '=' => "=",
            '(' => "(",
            ')' => ")",
            '[' => "[",
            ']' => "]",
            '{' => "{",
            '}' => "}",
            ';' => ";",
            ',' => ",",
            ':' => ":",
            '?' => "?",
            '#' => {
                // private name: `#ident`
                match self.peek2() {
                    Some(c2) if is_ident_start(c2) => {
                        self.bump(); // '#'
                        let mut s = String::new();
                        while let Some(c) = self.peek() {
                            if is_ident_part(c) {
                                s.push(c);
                                self.bump();
                            } else {
                                break;
                            }
                        }
                        return Ok(Tok::Hash(s));
                    }
                    _ => return Err(JsError::syntax("unexpected '#'")),
                }
            }
            _ => return Err(JsError::syntax(&format!("unexpected character {:?}", c))),
        };
        self.bump();
        Ok(Tok::Punct(p))
    }

    fn try_punct(&mut self, candidates: &[&'static str]) -> Option<&'static str> {
        for cand in candidates {
            if self.starts_with(cand) {
                for _ in 0..cand.chars().count() {
                    self.bump();
                }
                return Some(cand);
            }
        }
        None
    }
}

pub fn is_ident_start(c: char) -> bool {
    c == '$' || c == '_' || c.is_alphabetic() || (c as u32) > 0x7F && c.is_alphabetic()
}

pub fn is_ident_part(c: char) -> bool {
    c == '$' || c == '_' || c.is_alphanumeric() || c == '\u{200C}' || c == '\u{200D}'
}

fn push_char_utf16(units: &mut Vec<u16>, c: char) {
    let mut buf = [0u16; 2];
    units.extend_from_slice(c.encode_utf16(&mut buf));
}

fn validate_regex_flags(flags: &str) -> Result<(), JsError> {
    let mut seen = std::collections::HashSet::new();
    for c in flags.chars() {
        if !matches!(c, 'd' | 'g' | 'i' | 'm' | 's' | 'u' | 'y') {
            return Err(JsError::syntax(&format!("invalid regex flag {:?}", c)));
        }
        if !seen.insert(c) {
            return Err(JsError::syntax("duplicate regex flag"));
        }
    }
    Ok(())
}
