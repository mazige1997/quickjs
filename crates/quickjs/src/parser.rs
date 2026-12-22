//! Recursive-descent parser (mirrors quickjs's js_parse_program).

use crate::ast::*;
use crate::error::JsError;
use crate::lexer::{Lexer, Tok, Token};

pub fn parse_program(source: &str, is_module: bool) -> Result<Program, JsError> {
    let mut p = Parser::new(source, is_module)?;
    p.parse_program()
}

type PResult<T> = Result<T, JsError>;

struct Parser {
    lex: Lexer,
    /// current (not yet consumed) token
    cur: Token,
    /// one-token lookahead
    peeked: Option<Token>,
    is_module: bool,
    /// 延迟的 lexer 错误：peek/advance 遇到词法错误时记在这里并返回 Eof
    /// 占位 token，让解析循环自然终止，最后由 parse_program 统一返回。
    /// 原版 QuickJS 遇语法错误抛 SyntaxError 而非 panic，这里对齐该语义。
    lex_error: Option<JsError>,
}

impl Parser {
    fn new(source: &str, is_module: bool) -> Result<Parser, JsError> {
        let mut lex = Lexer::new(source);
        // module top-level allows await (top-level await); sloppy scripts don't
        lex.flags.in_async = is_module;
        lex.flags.in_generator = false;
        let cur = lex.next_token()?;
        Ok(Parser {
            lex,
            cur,
            peeked: None,
            is_module,
            lex_error: None,
        })
    }

    // -- token helpers ------------------------------------------------------

    fn peek(&mut self) -> &Tok {
        if self.peeked.is_none() {
            let t = match self.lex.next_token() {
                Ok(t) => t,
                Err(e) => {
                    // 不 panic：记录错误并返回 Eof 占位，让解析循环自然终止。
                    if self.lex_error.is_none() {
                        self.lex_error = Some(e);
                    }
                    Token { tok: Tok::Eof, had_newline: false, line: self.cur.line }
                }
            };
            self.peeked = Some(t);
        }
        &self.peeked.as_ref().expect("peeked").tok
    }

    /// Consume the current token and advance.
    fn advance(&mut self) -> Token {
        let next = match self.peeked.take() {
            Some(t) => t,
            None => match self.lex.next_token() {
                Ok(t) => t,
                Err(e) => {
                    if self.lex_error.is_none() {
                        self.lex_error = Some(e);
                    }
                    Token { tok: Tok::Eof, had_newline: false, line: self.cur.line }
                }
            },
        };
        std::mem::replace(&mut self.cur, next)
    }

    fn err<T>(&self, msg: impl Into<String>) -> PResult<T> {
        Err(JsError::syntax(&format!(
            "line {}: {}",
            self.cur.line,
            msg.into()
        )))
    }

    fn is_punct(&self, p: &str) -> bool {
        matches!(&self.cur.tok, Tok::Punct(q) if *q == p)
    }

    fn is_ellipsis(&self) -> bool {
        matches!(self.cur.tok, Tok::Ellipsis)
    }

    fn is_kw(&self, k: crate::lexer::Kw) -> bool {
        matches!(&self.cur.tok, Tok::Keyword(x) if *x == k)
    }

    fn eat_punct(&mut self, p: &str) -> bool {
        if self.is_punct(p) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn eat_kw(&mut self, k: crate::lexer::Kw) -> bool {
        if self.is_kw(k) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect_punct(&mut self, p: &str) -> PResult<()> {
        if self.eat_punct(p) {
            Ok(())
        } else {
            self.err(format!("expected '{}', found {:?}", p, self.cur.tok))
        }
    }

    fn expect_ident(&mut self) -> PResult<String> {
        match self.cur.tok.clone() {
            Tok::Ident(s) => {
                self.advance();
                Ok(s)
            }
            Tok::Keyword(k) if !k.is_reserved() => {
                let s = kw_to_str(k);
                self.advance();
                Ok(s)
            }
            t => self.err(format!("expected identifier, found {:?}", t)),
        }
    }

    /// Identifier or any keyword (lenient: real-world scripts use keywords
    /// like `default` as binding names).
    fn expect_ident_or_kw(&mut self) -> PResult<String> {
        match self.cur.tok.clone() {
            Tok::Ident(s) => {
                self.advance();
                Ok(s)
            }
            Tok::Keyword(k) => {
                let s = kw_to_str(k);
                self.advance();
                Ok(s)
            }
            Tok::Hash(s) => {
                self.advance();
                Ok(format!("#{}", s))
            }
            t => self.err(format!("expected identifier, found {:?}", t)),
        }
    }

    /// ASI: consume `;` or accept implicit end.
    fn expect_semi(&mut self) -> PResult<()> {
        if self.eat_punct(";") {
            return Ok(());
        }
        match &self.cur.tok {
            Tok::Punct("}") | Tok::Eof => Ok(()),
            _ if self.cur.had_newline => Ok(()),
            _ => self.err("expected ';'"),
        }
    }

    // -- arrow lookahead ----------------------------------------------------

    /// Save point including parser-side token state.
    fn checkpoint(&mut self) -> (crate::lexer::Checkpoint, Token, Option<Token>) {
        (self.lex.checkpoint(), self.cur.clone(), self.peeked.take())
    }

    fn restore(&mut self, cp: (crate::lexer::Checkpoint, Token, Option<Token>)) {
        self.lex.restore(cp.0);
        self.cur = cp.1;
        self.peeked = cp.2;
    }

    /// cur = `(`: scan to matching `)`, check for `=>`.
    fn paren_is_arrow_params(&mut self) -> bool {
        let cp = self.checkpoint();
        let mut depth = 0i32;
        let ok = loop {
            match &self.advance().tok {
                Tok::Punct("(") | Tok::Punct("[") | Tok::Punct("{") => depth += 1,
                Tok::Punct(")") | Tok::Punct("]") | Tok::Punct("}") => {
                    depth -= 1;
                    if depth == 0 {
                        break matches!(&self.cur.tok, Tok::Punct("=>"));
                    }
                    if depth < 0 {
                        break false;
                    }
                }
                Tok::Eof => break false,
                _ => {}
            }
        };
        self.restore(cp);
        ok
    }

    /// cur = Ident: check `=>` follows.
    fn ident_is_arrow(&mut self) -> bool {
        let cp = self.checkpoint();
        self.advance();
        let ok = matches!(&self.cur.tok, Tok::Punct("=>"));
        self.restore(cp);
        ok
    }

    /// cur = `async`: check `ident =>` or `( ... ) =>`.
    fn async_is_arrow(&mut self) -> bool {
        let cp = self.checkpoint();
        self.advance(); // skip async
        let ok = match &self.cur.tok {
            Tok::Ident(_) => {
                self.advance();
                matches!(&self.cur.tok, Tok::Punct("=>"))
            }
            Tok::Punct("(") => {
                let mut depth = 0i32;
                let mut r = false;
                loop {
                    match &self.advance().tok {
                        Tok::Punct("(") | Tok::Punct("[") | Tok::Punct("{") => depth += 1,
                        Tok::Punct(")") | Tok::Punct("]") | Tok::Punct("}") => {
                            depth -= 1;
                            if depth == 0 {
                                r = matches!(&self.cur.tok, Tok::Punct("=>"));
                                break;
                            }
                            if depth < 0 {
                                break;
                            }
                        }
                        Tok::Eof => break,
                        _ => {}
                    }
                }
                r
            }
            _ => false,
        };
        self.restore(cp);
        ok
    }

    // -- lookahead helpers ---------------------------------------------------

    fn peek_is_punct(&mut self, p: &str) -> bool {
        matches!(self.peek(), Tok::Punct(x) if *x == p)
    }

    fn peek_is_kw(&mut self, k: crate::lexer::Kw) -> bool {
        matches!(self.peek(), Tok::Keyword(x) if *x == k)
    }

    fn peek_is_ident(&mut self, name: &str) -> bool {
        matches!(self.peek(), Tok::Ident(s) if s == name)
    }

    // -- program ------------------------------------------------------------

    fn parse_program(&mut self) -> PResult<Program> {
        let mut body = Vec::new();
        let mut exports = Vec::new();
        let mut imports = Vec::new();
        loop {
            if matches!(self.cur.tok, Tok::Eof) {
                break;
            }
            if self.is_module {
                if self.is_kw(crate::lexer::Kw::Import) {
                    self.advance();
                    imports.extend(self.parse_import()?);
                    continue;
                }
                if self.is_kw(crate::lexer::Kw::Export) {
                    self.advance();
                    let e = self.parse_export()?;
                    exports.push(e);
                    continue;
                }
            }
            body.push(self.parse_stmt_list_item()?);
        }
        // 解析过程中若 lexer 报错，peek/advance 已返回 Eof 使循环终止，
        // 这里把真正的词法错误返回出去（对齐原版抛 SyntaxError 而非 panic）。
        if let Some(e) = self.lex_error.take() {
            return Err(e);
        }
        Ok(Program {
            body,
            is_module: self.is_module,
            exports,
            imports,
        })
    }

    // -- imports / exports ---------------------------------------------------

    fn parse_import(&mut self) -> PResult<Vec<ImportEntry>> {
        let line = self.cur.line;
        // `import "module";`
        if let Tok::Str(s) = self.cur.tok.clone() {
            self.advance();
            self.expect_semi()?;
            return Ok(vec![ImportEntry {
                module: s.to_string_lossy(),
                clause: None,
                line,
            }]);
        }
        let mut entries = Vec::new();
        // default binding?
        if matches!(self.cur.tok, Tok::Ident(_))
            || (matches!(self.cur.tok, Tok::Keyword(_)) && !self.is_punct("{") && !self.is_punct("*"))
        {
            let name = self.expect_ident_or_kw()?;
            if self.eat_punct(",") {
                entries.push(ImportEntry {
                    module: String::new(), // filled below
                    clause: Some(ImportClause::Default(name)),
                    line,
                });
            } else {
                entries.push(ImportEntry {
                    module: String::new(),
                    clause: Some(ImportClause::Default(name)),
                    line,
                });
            }
        }
        // namespace or named clause
        if self.eat_punct("*") {
            self.expect_kw_text("as")?;
            let name = self.expect_ident_or_kw()?;
            entries.push(ImportEntry {
                module: String::new(),
                clause: Some(ImportClause::Namespace(name)),
                line,
            });
        } else if self.is_punct("{") {
            let named = self.parse_named_imports()?;
            entries.push(ImportEntry {
                module: String::new(),
                clause: Some(ImportClause::Named(named)),
                line,
            });
        }
        if entries.is_empty() {
            return self.err("invalid import clause");
        }
        self.expect_kw_text("from")?;
        let module = self.expect_module_name()?;
        self.expect_semi()?;
        for e in &mut entries {
            e.module = module.clone();
        }
        Ok(entries)
    }

    fn parse_named_imports(&mut self) -> PResult<Vec<(String, Option<String>)>> {
        let mut out = Vec::new();
        self.expect_punct("{")?;
        loop {
            if self.eat_punct("}") {
                break;
            }
            let imported = self.expect_ident_or_kw()?;
            let local = if self.peek_is_ident("as") {
                self.advance();
                self.expect_ident_or_kw()?
            } else {
                imported.clone()
            };
            out.push((imported, Some(local)));
            if !self.eat_punct(",") {
                self.expect_punct("}")?;
                break;
            }
        }
        Ok(out)
    }

    fn expect_kw_text(&mut self, word: &str) -> PResult<()> {
        match self.cur.tok.clone() {
            Tok::Ident(s) if s == word => {
                self.advance();
                Ok(())
            }
            t => self.err(format!("expected '{}', found {:?}", word, t)),
        }
    }

    fn expect_module_name(&mut self) -> PResult<String> {
        match self.cur.tok.clone() {
            Tok::Str(s) => {
                self.advance();
                Ok(s.to_string_lossy())
            }
            t => self.err(format!("expected module string, found {:?}", t)),
        }
    }

    fn parse_export(&mut self) -> PResult<ExportEntry> {
        let line = self.cur.line;
        if self.eat_punct("*") {
            // after `*` the next token (cur) is `as`/`from`
            let ns = if matches!(self.cur.tok, Tok::Ident(ref s) if s == "as") {
                self.advance();
                Some(self.expect_ident_or_kw()?)
            } else {
                None
            };
            let is_from = matches!(self.cur.tok, Tok::Ident(ref s) if s == "from");
            if is_from {
                self.advance();
                let module = self.expect_module_name()?;
                self.expect_semi()?;
                return Ok(ExportEntry {
                    module: Some(module),
                    clause: ExportClause::StarFrom(ns, String::new()),
                    line,
                });
            }
            return self.err("expected 'from' after export *");
        }
        if self.is_kw(crate::lexer::Kw::Default) {
            self.advance();
            if self.is_kw(crate::lexer::Kw::Function)
                || (self.is_kw(crate::lexer::Kw::Async) && self.peek_is_kw(crate::lexer::Kw::Function))
            {
                let mut f = self.parse_function_decl(true)?;
                if f.name.is_empty() {
                    f.name = "default".to_string();
                }
                let local = f.name.clone();
                return Ok(ExportEntry {
                    module: None,
                    clause: ExportClause::Default(Box::new(Stmt::Function(Box::new(f))), local),
                    line,
                });
            }
            if self.is_kw(crate::lexer::Kw::Class) {
                let mut c = self.parse_class_decl(true)?;
                if c.name.is_none() {
                    c.name = Some("default".to_string());
                }
                let local = c.name.clone().unwrap_or_else(|| "default".to_string());
                return Ok(ExportEntry {
                    module: None,
                    clause: ExportClause::Default(Box::new(Stmt::Class(Box::new(c))), local),
                    line,
                });
            }
            let e = self.parse_assignment_expr()?;
            self.expect_semi()?;
            return Ok(ExportEntry {
                module: None,
                clause: ExportClause::Default(
                    Box::new(Stmt::Var(
                        VarKind::Const,
                        vec![Declarator {
                            pattern: Pattern::Ident("default".to_string()),
                            init: Some(e),
                        }],
                    )),
                    "default".to_string(),
                ),
                line,
            });
        }
        if self.is_punct("{") {
            let named = self.parse_named_exports()?;
            let is_from = matches!(self.cur.tok, Tok::Ident(ref s) if s == "from");
            let module = if is_from {
                self.advance();
                Some(self.expect_module_name()?)
            } else {
                None
            };
            self.expect_semi()?;
            return Ok(ExportEntry {
                module,
                clause: ExportClause::Named(named),
                line,
            });
        }
        if self.is_kw(crate::lexer::Kw::Var)
            || self.is_kw(crate::lexer::Kw::Let)
            || self.is_kw(crate::lexer::Kw::Const)
        {
            let kind = self.parse_var_kind()?;
            let decls = self.parse_var_declarator_list()?;
            self.expect_semi()?;
            return Ok(ExportEntry {
                module: None,
                clause: ExportClause::Decl(vec![Stmt::Var(kind, decls)]),
                line,
            });
        }
        if self.is_kw(crate::lexer::Kw::Function)
            || (self.is_kw(crate::lexer::Kw::Async) && self.peek_is_kw(crate::lexer::Kw::Function))
        {
            let f = self.parse_function_decl(false)?;
            let name = f.name.clone();
            return Ok(ExportEntry {
                module: None,
                clause: ExportClause::Decl(vec![
                    Stmt::Function(Box::new(f)),
                    Stmt::Var(
                        VarKind::Var,
                        vec![Declarator {
                            pattern: Pattern::Ident(name),
                            init: None,
                        }],
                    ),
                ]),
                line,
            });
        }
        if self.is_kw(crate::lexer::Kw::Class) {
            let c = self.parse_class_decl(false)?;
            let name = c.name.clone().unwrap_or_default();
            return Ok(ExportEntry {
                module: None,
                clause: ExportClause::Decl(vec![
                    Stmt::Class(Box::new(c)),
                    Stmt::Var(
                        VarKind::Var,
                        vec![Declarator {
                            pattern: Pattern::Ident(name),
                            init: None,
                        }],
                    ),
                ]),
                line,
            });
        }
        self.err("invalid export declaration")
    }

    fn parse_named_exports(&mut self) -> PResult<Vec<(String, Option<String>)>> {
        let mut out = Vec::new();
        self.expect_punct("{")?;
        loop {
            if self.eat_punct("}") {
                break;
            }
            let local = self.expect_ident_or_kw()?;
            let exported = if self.peek_is_ident("as") {
                self.advance();
                Some(self.expect_ident_or_kw()?)
            } else {
                None
            };
            out.push((local, exported));
            if !self.eat_punct(",") {
                self.expect_punct("}")?;
                break;
            }
        }
        Ok(out)
    }

    // -- statements ----------------------------------------------------------

    fn parse_stmt_list_item(&mut self) -> PResult<Stmt> {
        // label
        if let Tok::Ident(name) = self.cur.tok.clone() {
            if self.peek_is_punct(":") {
                self.advance();
                self.advance();
                let body = self.parse_stmt_list_item()?;
                return Ok(Stmt::Labeled(name, Box::new(body)));
            }
        }
        self.parse_statement()
    }

    fn parse_statement(&mut self) -> PResult<Stmt> {
        match self.cur.tok.clone() {
            Tok::Punct("{") => {
                self.advance();
                Ok(Stmt::Block(self.parse_block_body()?))
            }
            Tok::Punct(";") => {
                self.advance();
                Ok(Stmt::Empty)
            }
            Tok::Keyword(k) => self.parse_keyword_stmt(k),
            Tok::Ident(_) => {
                if matches!(self.cur.tok, Tok::Ident(ref s) if s == "let")
                    && self.starts_let_decl()
                {
                    self.advance();
                    let decls = self.parse_var_declarator_list()?;
                    self.expect_semi()?;
                    return Ok(Stmt::Var(VarKind::Let, decls));
                }
                let e = self.parse_expression()?;
                self.expect_semi()?;
                Ok(Stmt::Expr(e))
            }
            _ => {
                let e = self.parse_expression()?;
                self.expect_semi()?;
                Ok(Stmt::Expr(e))
            }
        }
    }

    fn starts_let_decl(&mut self) -> bool {
        matches!(
            self.peek(),
            Tok::Ident(_) | Tok::Punct("[") | Tok::Punct("{")
        )
    }

    fn parse_block_body(&mut self) -> PResult<Vec<Stmt>> {
        let mut out = Vec::new();
        loop {
            if self.eat_punct("}") {
                break;
            }
            if matches!(self.cur.tok, Tok::Eof) {
                return self.err("unexpected end of block");
            }
            out.push(self.parse_stmt_list_item()?);
        }
        Ok(out)
    }

    fn parse_keyword_stmt(&mut self, k: crate::lexer::Kw) -> PResult<Stmt> {
        use crate::lexer::Kw::*;
        match k {
            Var | Let | Const => {
                let kind = self.parse_var_kind()?;
                let decls = self.parse_var_declarator_list()?;
                self.expect_semi()?;
                Ok(Stmt::Var(kind, decls))
            }
            Function => {
                let f = self.parse_function_decl(false)?;
                Ok(Stmt::Function(Box::new(f)))
            }
            Class => {
                let c = self.parse_class_decl(false)?;
                Ok(Stmt::Class(Box::new(c)))
            }
            Async => {
                if self.peek_is_kw(Function) {
                    let f = self.parse_function_decl(false)?;
                    return Ok(Stmt::Function(Box::new(f)));
                }
                let e = self.parse_expression()?;
                self.expect_semi()?;
                Ok(Stmt::Expr(e))
            }
            Return => {
                self.advance();
                let value = if self.is_punct(";")
                    || self.is_punct("}")
                    || matches!(self.cur.tok, Tok::Eof)
                    || self.cur.had_newline
                {
                    None
                } else {
                    Some(self.parse_expression()?)
                };
                self.expect_semi()?;
                Ok(Stmt::Return(value))
            }
            Break => {
                self.advance();
                let label = if !self.cur.had_newline && matches!(self.cur.tok, Tok::Ident(_)) {
                    Some(self.expect_ident()?)
                } else {
                    None
                };
                self.expect_semi()?;
                Ok(Stmt::Break(label))
            }
            Continue => {
                self.advance();
                let label = if !self.cur.had_newline && matches!(self.cur.tok, Tok::Ident(_)) {
                    Some(self.expect_ident()?)
                } else {
                    None
                };
                self.expect_semi()?;
                Ok(Stmt::Continue(label))
            }
            If => {
                self.advance();
                self.expect_punct("(")?;
                let test = self.parse_expression()?;
                self.expect_punct(")")?;
                let cons = Box::new(self.parse_stmt_list_item()?);
                let alt = if self.eat_kw(Else) {
                    Some(Box::new(self.parse_stmt_list_item()?))
                } else {
                    None
                };
                Ok(Stmt::If(test, cons, alt))
            }
            While => {
                self.advance();
                self.expect_punct("(")?;
                let test = self.parse_expression()?;
                self.expect_punct(")")?;
                let body = Box::new(self.parse_stmt_list_item()?);
                Ok(Stmt::While(test, body))
            }
            Do => {
                self.advance();
                let body = Box::new(self.parse_stmt_list_item()?);
                if !self.eat_kw(While) {
                    return self.err("expected 'while' after do body");
                }
                self.expect_punct("(")?;
                let test = self.parse_expression()?;
                self.expect_punct(")")?;
                self.eat_punct(";");
                Ok(Stmt::DoWhile(body, test))
            }
            For => self.parse_for(),
            Switch => {
                self.advance();
                self.expect_punct("(")?;
                let disc = self.parse_expression()?;
                self.expect_punct(")")?;
                self.expect_punct("{")?;
                let mut cases = Vec::new();
                loop {
                    if self.eat_punct("}") {
                        break;
                    }
                    let test = if self.eat_kw(Case) {
                        Some(self.parse_expression()?)
                    } else if self.eat_kw(Default) {
                        None
                    } else {
                        return self.err("expected 'case' or 'default'");
                    };
                    self.expect_punct(":")?;
                    let mut body = Vec::new();
                    while !self.is_punct("}") && !self.is_kw(Case) && !self.is_kw(Default) {
                        if matches!(self.cur.tok, Tok::Eof) {
                            return self.err("unexpected EOF in switch");
                        }
                        body.push(self.parse_stmt_list_item()?);
                    }
                    cases.push(SwitchCase { test, body });
                }
                Ok(Stmt::Switch(disc, cases))
            }
            Throw => {
                self.advance();
                if self.cur.had_newline {
                    return self.err("newline after throw");
                }
                let e = self.parse_expression()?;
                self.expect_semi()?;
                Ok(Stmt::Throw(e))
            }
            Try => {
                self.advance();
                if !self.is_punct("{") {
                    return self.err("expected block after try");
                }
                self.advance();
                let block = self.parse_block_body()?;
                let mut catch_param = None;
                let mut catch_block = None;
                let mut finally_block = None;
                if self.eat_kw(Catch) {
                    if self.eat_punct("(") {
                        catch_param = Some(self.parse_binding_pattern()?);
                        self.expect_punct(")")?;
                    }
                    if !self.is_punct("{") {
                        return self.err("expected block after catch");
                    }
                    self.advance();
                    catch_block = Some(self.parse_block_body()?);
                }
                if self.eat_kw(Finally) {
                    if !self.is_punct("{") {
                        return self.err("expected block after finally");
                    }
                    self.advance();
                    finally_block = Some(self.parse_block_body()?);
                }
                if catch_block.is_none() && finally_block.is_none() {
                    return self.err("missing catch/finally after try");
                }
                Ok(Stmt::Try {
                    block,
                    catch_param,
                    catch_block,
                    finally_block,
                })
            }
            Debugger => {
                self.advance();
                self.expect_semi()?;
                Ok(Stmt::Debugger)
            }
            With => self.err("'with' statements are not supported"),
            // contextual keywords & expression starters
            Get | Set | Static | Of | Yield | Await => {
                let e = self.parse_expression()?;
                self.expect_semi()?;
                Ok(Stmt::Expr(e))
            }
            _ => {
                // New/Typeof/Delete/This/Null/True/False etc. start expressions
                let e = self.parse_expression()?;
                self.expect_semi()?;
                Ok(Stmt::Expr(e))
            }
        }
    }

    fn parse_var_kind(&mut self) -> PResult<VarKind> {
        let k = match self.cur.tok {
            Tok::Keyword(crate::lexer::Kw::Var) => VarKind::Var,
            Tok::Keyword(crate::lexer::Kw::Let) => VarKind::Let,
            Tok::Keyword(crate::lexer::Kw::Const) => VarKind::Const,
            ref t => return self.err(format!("expected var/let/const, found {:?}", t)),
        };
        self.advance();
        Ok(k)
    }

    fn parse_var_declarator_list(&mut self) -> PResult<Vec<Declarator>> {
        let mut out = Vec::new();
        loop {
            let pattern = self.parse_binding_pattern()?;
            let init = if self.eat_punct("=") {
                Some(self.parse_assignment_expr()?)
            } else {
                None
            };
            out.push(Declarator { pattern, init });
            if !self.eat_punct(",") {
                break;
            }
        }
        Ok(out)
    }

    fn parse_for(&mut self) -> PResult<Stmt> {
        self.advance(); // for
        self.expect_punct("(")?;
        let for_await = if matches!(self.cur.tok, Tok::Ident(ref s) if s == "await")
            || self.is_kw(crate::lexer::Kw::Await)
        {
            self.advance();
            true
        } else {
            false
        };

        // empty init: for (;;) / for (; x; )
        if self.eat_punct(";") {
            return self.parse_for_body_rest(None);
        }

        // declaration head?
        let is_decl = match &self.cur.tok {
            Tok::Keyword(crate::lexer::Kw::Var) => Some(VarKind::Var),
            Tok::Keyword(crate::lexer::Kw::Const) => Some(VarKind::Const),
            Tok::Keyword(crate::lexer::Kw::Let) => Some(VarKind::Let),
            Tok::Ident(ref s) if s == "let" => Some(VarKind::Let),
            _ => None,
        };

        if let Some(kind) = is_decl {
            self.advance(); // consume var/let/const
            let pattern = self.parse_binding_pattern()?;
            if matches!(self.cur.tok, Tok::Keyword(crate::lexer::Kw::Of)) {
                self.advance();
                let of_expr = self.parse_assignment_expr()?;
                self.expect_punct(")")?;
                let body = Box::new(self.parse_stmt_list_item()?);
                return Ok(Stmt::ForInOf {
                    head: ForInOfHead::Decl(kind, pattern, of_expr, for_await, false),
                    body,
                });
            }
            if self.is_kw(crate::lexer::Kw::In) {
                self.advance();
                let in_expr = self.parse_expression()?;
                self.expect_punct(")")?;
                let body = Box::new(self.parse_stmt_list_item()?);
                return Ok(Stmt::ForInOf {
                    head: ForInOfHead::Decl(kind, pattern, in_expr, false, true),
                    body,
                });
            }
            // classic for with declaration: parse remaining declarators
            let mut decls = Vec::new();
            let init = if self.eat_punct("=") {
                Some(self.parse_assignment_expr_no_in()?)
            } else {
                None
            };
            decls.push(Declarator { pattern, init });
            while self.eat_punct(",") {
                let p = self.parse_binding_pattern()?;
                let i = if self.eat_punct("=") {
                    Some(self.parse_assignment_expr_no_in()?)
                } else {
                    None
                };
                decls.push(Declarator { pattern: p, init: i });
            }
            self.expect_punct(";")?;
            return self.parse_for_body_rest(Some(ForHead::Var(kind, decls)));
        }

        // expression head
        let expr = self.parse_expression_no_in()?;
        if matches!(self.cur.tok, Tok::Keyword(crate::lexer::Kw::Of)) {
            self.advance();
            let of_expr = self.parse_assignment_expr()?;
            self.expect_punct(")")?;
            let pattern = expr_to_pattern(expr)?;
            let body = Box::new(self.parse_stmt_list_item()?);
            return Ok(Stmt::ForInOf {
                head: ForInOfHead::Expr(pattern, of_expr, false),
                body,
            });
        }
        if self.is_kw(crate::lexer::Kw::In) {
            self.advance();
            let in_expr = self.parse_expression()?;
            self.expect_punct(")")?;
            let pattern = expr_to_pattern(expr)?;
            let body = Box::new(self.parse_stmt_list_item()?);
            return Ok(Stmt::ForInOf {
                head: ForInOfHead::Expr(pattern, in_expr, true),
                body,
            });
        }
        self.expect_punct(";")?;
        self.parse_for_body_rest(Some(ForHead::Expr(expr)))
    }

    fn parse_for_body_rest(&mut self, init: Option<ForHead>) -> PResult<Stmt> {
        let test = if self.is_punct(";") {
            None
        } else {
            Some(self.parse_expression()?)
        };
        self.expect_punct(";")?;
        let update = if self.is_punct(")") {
            None
        } else {
            Some(self.parse_expression()?)
        };
        self.expect_punct(")")?;
        let body = Box::new(self.parse_stmt_list_item()?);
        Ok(Stmt::For {
            init,
            test,
            update,
            body,
        })
    }

    fn parse_expression_no_in(&mut self) -> PResult<Expr> {
        let first = self.parse_assignment_expr_no_in()?;
        if !self.is_punct(",") {
            return Ok(first);
        }
        let mut list = vec![first];
        while self.eat_punct(",") {
            list.push(self.parse_assignment_expr_no_in()?);
        }
        Ok(Expr::Sequence(list))
    }

    // -- functions & classes ---------------------------------------------------

    fn parse_function_decl(&mut self, allow_anonymous: bool) -> PResult<FuncDecl> {
        let mut is_async = false;
        if self.is_kw(crate::lexer::Kw::Async) {
            is_async = true;
            self.advance();
        }
        if !self.eat_kw(crate::lexer::Kw::Function) {
            return self.err("expected 'function'");
        }
        let is_generator = self.eat_punct("*");
        let saved_flags = (self.lex.flags.in_async, self.lex.flags.in_generator);
        self.lex.flags.in_async = is_async;
        self.lex.flags.in_generator = is_generator;
        let name = if !self.is_punct("(") {
            self.expect_ident_or_kw()?
        } else if allow_anonymous {
            String::new()
        } else {
            return self.err("function declaration requires a name");
        };
        let params = self.parse_params()?;
        let body = self.parse_function_body()?;
        self.lex.flags.in_async = saved_flags.0;
        self.lex.flags.in_generator = saved_flags.1;
        Ok(FuncDecl {
            name,
            params,
            body,
            is_async,
            is_generator,
        })
    }

    fn parse_params(&mut self) -> PResult<Vec<Pattern>> {
        self.expect_punct("(")?;
        let mut params = Vec::new();
        loop {
            if self.eat_punct(")") {
                break;
            }
            if self.is_ellipsis() {
                self.advance();
                let p = self.parse_binding_pattern()?;
                params.push(Pattern::Rest(Box::new(p)));
                self.expect_punct(")")?;
                break;
            }
            let p = self.parse_binding_pattern()?;
            let p = if self.eat_punct("=") {
                Pattern::Assign(Box::new(p), self.parse_assignment_expr()?)
            } else {
                p
            };
            params.push(p);
            if !self.eat_punct(",") {
                self.expect_punct(")")?;
                break;
            }
        }
        Ok(params)
    }

    fn parse_function_body(&mut self) -> PResult<FuncBody> {
        if !self.is_punct("{") {
            return self.err("expected function body");
        }
        self.advance();
        let stmts = self.parse_block_body()?;
        Ok(FuncBody { stmts })
    }

    fn parse_class_decl(&mut self, allow_anonymous: bool) -> PResult<ClassDecl> {
        self.advance(); // class
        let name = if !self.is_kw(crate::lexer::Kw::Extends) && !self.is_punct("{") {
            Some(self.expect_ident_or_kw()?)
        } else if allow_anonymous {
            None
        } else {
            return self.err("class declaration requires a name");
        };
        let extends = if self.eat_kw(crate::lexer::Kw::Extends) {
            Some(self.parse_lhs_expr()?)
        } else {
            None
        };
        self.expect_punct("{")?;
        let mut elements = Vec::new();
        loop {
            if self.eat_punct("}") {
                break;
            }
            if self.eat_punct(";") {
                continue;
            }
            let el = self.parse_class_element()?;
            elements.push(el);
        }
        Ok(ClassDecl {
            name,
            extends,
            elements,
        })
    }

    fn parse_class_element(&mut self) -> PResult<ClassElement> {
        let mut is_static = false;
        if self.is_kw(crate::lexer::Kw::Static)
            && !self.peek_is_punct("(")
            && !self.peek_is_punct("=")
            && !self.peek_is_punct(";")
            && !self.peek_is_punct("}")
        {
            self.advance();
            is_static = true;
        }
        let mut is_async = false;
        let mut kind = ClassMemberKind::Method;
        let mut is_generator = false;
        loop {
            if self.is_kw(crate::lexer::Kw::Async)
                && !self.peek_is_punct("(")
                && !self.peek_is_punct("=")
                && !self.peek_is_punct(";")
                && !self.peek_is_punct("}")
            {
                self.advance();
                is_async = true;
                continue;
            }
            if self.is_punct("*") {
                self.advance();
                is_generator = true;
                continue;
            }
            if self.is_kw(crate::lexer::Kw::Get)
                && !self.peek_is_punct("(")
                && !self.peek_is_punct("=")
                && !self.peek_is_punct(";")
                && !self.peek_is_punct("}")
            {
                self.advance();
                kind = ClassMemberKind::Getter;
                continue;
            }
            if self.is_kw(crate::lexer::Kw::Set)
                && !self.peek_is_punct("(")
                && !self.peek_is_punct("=")
                && !self.peek_is_punct(";")
                && !self.peek_is_punct("}")
            {
                self.advance();
                kind = ClassMemberKind::Setter;
                continue;
            }
            break;
        }

        // key
        let key = if self.is_punct("[") {
            self.advance();
            let e = self.parse_assignment_expr()?;
            self.expect_punct("]")?;
            ClassKey::Expr(e)
        } else if let Tok::Hash(s) = self.cur.tok.clone() {
            self.advance();
            ClassKey::Private(s)
        } else {
            match self.cur.tok.clone() {
                Tok::Ident(s) => {
                    self.advance();
                    ClassKey::Ident(s)
                }
                Tok::Keyword(k) => {
                    let s = kw_to_str(k);
                    self.advance();
                    ClassKey::Ident(s)
                }
                Tok::Str(s) => {
                    self.advance();
                    ClassKey::Expr(Expr::String(s))
                }
                Tok::Num(n) => {
                    self.advance();
                    ClassKey::Expr(Expr::Number(n))
                }
                t => return self.err(format!("invalid class member key, found {:?}", t)),
            }
        };

        // class field?
        if self.is_punct("=") {
            self.advance();
            let init = if self.is_punct(";") || self.is_punct("}") {
                Expr::Ident("undefined".to_string())
            } else {
                self.parse_assignment_expr()?
            };
            self.eat_punct(";");
            return Ok(ClassElement {
                is_static,
                key,
                kind: ClassMemberKind::Field,
                function: None,
                field_init: Some(init),
            });
        }
        if self.is_punct(";") || self.is_punct("}") {
            // field without initializer
            self.eat_punct(";");
            return Ok(ClassElement {
                is_static,
                key,
                kind: ClassMemberKind::Field,
                function: None,
                field_init: None,
            });
        }

        let params = if kind == ClassMemberKind::Setter {
            let ps = self.parse_params()?;
            if ps.len() != 1 {
                return self.err("setter must have exactly one parameter");
            }
            ps
        } else if kind == ClassMemberKind::Getter {
            let ps = self.parse_params()?;
            if !ps.is_empty() {
                return self.err("getter must have no parameters");
            }
            ps
        } else {
            self.parse_params()?
        };
        let saved_flags = (self.lex.flags.in_async, self.lex.flags.in_generator);
        self.lex.flags.in_async = is_async;
        self.lex.flags.in_generator = is_generator;
        let body = self.parse_function_body()?;
        self.lex.flags.in_async = saved_flags.0;
        self.lex.flags.in_generator = saved_flags.1;
        Ok(ClassElement {
            is_static,
            key,
            kind,
            function: Some(FuncDecl {
                name: String::new(),
                params,
                body,
                is_async,
                is_generator,
            }),
            field_init: None,
        })
    }

    // -- binding patterns -----------------------------------------------------

    fn parse_binding_pattern(&mut self) -> PResult<Pattern> {
        match self.cur.tok.clone() {
            Tok::Ident(s) => {
                self.advance();
                Ok(Pattern::Ident(s))
            }
            Tok::Keyword(k) if !k.is_reserved() => {
                let s = kw_to_str(k);
                self.advance();
                Ok(Pattern::Ident(s))
            }
            Tok::Punct("[") => {
                self.advance();
                let mut elems: Vec<Option<Pattern>> = Vec::new();
                let mut rest = None;
                loop {
                    if self.eat_punct("]") {
                        break;
                    }
                    if self.is_punct(",") {
                        self.advance();
                        elems.push(None);
                        continue;
                    }
                    if self.is_ellipsis() {
                        self.advance();
                        let p = self.parse_binding_pattern()?;
                        rest = Some(Box::new(p));
                        self.expect_punct("]")?;
                        break;
                    }
                    let p = self.parse_binding_pattern()?;
                    let p = if self.eat_punct("=") {
                        Pattern::Assign(Box::new(p), self.parse_assignment_expr()?)
                    } else {
                        p
                    };
                    elems.push(Some(p));
                    if !self.eat_punct(",") {
                        self.expect_punct("]")?;
                        break;
                    }
                }
                Ok(Pattern::Array(elems, rest))
            }
            Tok::Punct("{") => {
                self.advance();
                let mut props = Vec::new();
                let mut rest = None;
                loop {
                    if self.eat_punct("}") {
                        break;
                    }
                    if self.is_ellipsis() {
                        self.advance();
                        let p = self.parse_binding_pattern()?;
                        rest = Some(Box::new(p));
                        self.expect_punct("}")?;
                        break;
                    }
                    let prop = self.parse_obj_pat_prop()?;
                    props.push(prop);
                    if !self.eat_punct(",") {
                        self.expect_punct("}")?;
                        break;
                    }
                }
                Ok(Pattern::Object(props, rest))
            }
            t => self.err(format!("invalid binding pattern, found {:?}", t)),
        }
    }

    fn parse_obj_pat_prop(&mut self) -> PResult<ObjPatProp> {
        match self.cur.tok.clone() {
            Tok::Ident(s) => {
                self.advance();
                if self.eat_punct(":") {
                    let value = self.parse_binding_pattern()?;
                    Ok(ObjPatProp {
                        key: PatPropKey::Static(s),
                        value,
                    })
                } else if self.eat_punct("=") {
                    let init = self.parse_assignment_expr()?;
                    Ok(ObjPatProp {
                        key: PatPropKey::Shorthand(s.clone()),
                        value: Pattern::Assign(Box::new(Pattern::Ident(s)), init),
                    })
                } else {
                    Ok(ObjPatProp {
                        key: PatPropKey::Shorthand(s.clone()),
                        value: Pattern::Ident(s),
                    })
                }
            }
            Tok::Keyword(k) => {
                let s = kw_to_str(k);
                self.advance();
                if self.eat_punct(":") {
                    let value = self.parse_binding_pattern()?;
                    Ok(ObjPatProp {
                        key: PatPropKey::Static(s),
                        value,
                    })
                } else if self.eat_punct("=") {
                    let init = self.parse_assignment_expr()?;
                    Ok(ObjPatProp {
                        key: PatPropKey::Shorthand(s.clone()),
                        value: Pattern::Assign(Box::new(Pattern::Ident(s)), init),
                    })
                } else {
                    Ok(ObjPatProp {
                        key: PatPropKey::Shorthand(s.clone()),
                        value: Pattern::Ident(s),
                    })
                }
            }
            Tok::Str(s) => {
                self.advance();
                self.expect_punct(":")?;
                let value = self.parse_binding_pattern()?;
                Ok(ObjPatProp {
                    key: PatPropKey::Static(s.to_string_lossy()),
                    value,
                })
            }
            Tok::Num(n) => {
                self.advance();
                self.expect_punct(":")?;
                let value = self.parse_binding_pattern()?;
                Ok(ObjPatProp {
                    key: PatPropKey::Static(crate::builtins::number::number_to_string(n)),
                    value,
                })
            }
            Tok::Punct("[") => {
                self.advance();
                let e = self.parse_assignment_expr()?;
                self.expect_punct("]")?;
                self.expect_punct(":")?;
                let value = self.parse_binding_pattern()?;
                Ok(ObjPatProp {
                    key: PatPropKey::Computed(e),
                    value,
                })
            }
            t => self.err(format!("invalid object pattern property, found {:?}", t)),
        }
    }

    // -- expressions -----------------------------------------------------------

    fn parse_expression(&mut self) -> PResult<Expr> {
        let first = self.parse_assignment_expr()?;
        if !self.is_punct(",") {
            return Ok(first);
        }
        let mut list = vec![first];
        while self.eat_punct(",") {
            list.push(self.parse_assignment_expr()?);
        }
        Ok(Expr::Sequence(list))
    }

    fn parse_assignment_expr(&mut self) -> PResult<Expr> {
        self.parse_assignment_expr_inner(true)
    }

    fn parse_assignment_expr_no_in(&mut self) -> PResult<Expr> {
        self.parse_assignment_expr_inner(false)
    }

    fn parse_assignment_expr_inner(&mut self, allow_in: bool) -> PResult<Expr> {
        // arrow functions
        if self.is_kw(crate::lexer::Kw::Async) && self.async_is_arrow() {
            self.advance(); // async
            let params = self.parse_params()?;
            self.expect_punct("=>")?;
            return self.parse_arrow_rest(params, true);
        }
        if matches!(self.cur.tok, Tok::Ident(_)) && self.ident_is_arrow() {
            let name = self.expect_ident()?;
            self.expect_punct("=>")?;
            return self.parse_arrow_rest(vec![Pattern::Ident(name)], false);
        }
        if self.is_punct("(") && self.paren_is_arrow_params() {
            let params = self.parse_params()?;
            self.expect_punct("=>")?;
            return self.parse_arrow_rest(params, false);
        }

        // yield
        if self.is_kw(crate::lexer::Kw::Yield) && self.lex.flags.in_generator {
            self.advance();
            let star = self.eat_punct("*");
            let arg = if star
                || (!self.is_punct(")")
                    && !self.is_punct("]")
                    && !self.is_punct("}")
                    && !self.is_punct(",")
                    && !self.is_punct(";")
                    && !self.is_punct(":")
                    && !matches!(self.cur.tok, Tok::Eof)
                    && !self.cur.had_newline)
            {
                Some(Box::new(self.parse_assignment_expr()?))
            } else {
                None
            };
            return Ok(Expr::Yield { star, arg });
        }

        let lhs = self.parse_conditional_expr(allow_in)?;

        let op = match &self.cur.tok {
            Tok::Punct("=") => Some(AssignOp::Eq),
            Tok::Punct("+=") => Some(AssignOp::Add),
            Tok::Punct("-=") => Some(AssignOp::Sub),
            Tok::Punct("*=") => Some(AssignOp::Mul),
            Tok::Punct("/=") => Some(AssignOp::Div),
            Tok::Punct("%=") => Some(AssignOp::Mod),
            Tok::Punct("**=") => Some(AssignOp::Pow),
            Tok::Punct("<<=") => Some(AssignOp::Shl),
            Tok::Punct(">>=") => Some(AssignOp::Shr),
            Tok::Punct(">>>=") => Some(AssignOp::UShr),
            Tok::Punct("&=") => Some(AssignOp::BitAnd),
            Tok::Punct("|=") => Some(AssignOp::BitOr),
            Tok::Punct("^=") => Some(AssignOp::BitXor),
            Tok::Punct("&&=") => Some(AssignOp::LogicalAnd),
            Tok::Punct("||=") => Some(AssignOp::LogicalOr),
            Tok::Punct("??=") => Some(AssignOp::Nullish),
            _ => None,
        };
        if let Some(op) = op {
            self.advance();
            let rhs = Box::new(self.parse_assignment_expr()?);
            let lhs = Box::new(lhs);
            return Ok(Expr::Assign(op, lhs, rhs));
        }
        Ok(lhs)
    }

    fn parse_arrow_rest(&mut self, params: Vec<Pattern>, is_async: bool) -> PResult<Expr> {
        let saved_flags = (self.lex.flags.in_async, self.lex.flags.in_generator);
        self.lex.flags.in_async = is_async;
        self.lex.flags.in_generator = false;
        let body = if self.is_punct("{") {
            self.advance();
            let stmts = self.parse_block_body()?;
            ArrowBody::Stmts(stmts)
        } else {
            ArrowBody::Expr(Box::new(self.parse_assignment_expr()?))
        };
        self.lex.flags.in_async = saved_flags.0;
        self.lex.flags.in_generator = saved_flags.1;
        Ok(Expr::Arrow {
            params,
            body: Box::new(body),
            is_async,
        })
    }

    fn parse_conditional_expr(&mut self, allow_in: bool) -> PResult<Expr> {
        let test = self.parse_binary_expr(0, allow_in)?;
        if self.is_punct("?") {
            self.advance();
            let cons = self.parse_assignment_expr()?;
            self.expect_punct(":")?;
            let alt = self.parse_assignment_expr_inner(allow_in)?;
            return Ok(Expr::Conditional(Box::new(test), Box::new(cons), Box::new(alt)));
        }
        Ok(test)
    }

    fn bin_prec(&self, tok: &Tok, allow_in: bool) -> Option<(u8, bool)> {
        match tok {
            Tok::Punct("??") => Some((1, false)),
            Tok::Punct("||") => Some((2, false)),
            Tok::Punct("&&") => Some((3, false)),
            Tok::Punct("|") => Some((4, false)),
            Tok::Punct("^") => Some((5, false)),
            Tok::Punct("&") => Some((6, false)),
            Tok::Punct("==") | Tok::Punct("!=") | Tok::Punct("===") | Tok::Punct("!==") => {
                Some((7, false))
            }
            Tok::Keyword(crate::lexer::Kw::In) if allow_in => Some((8, false)),
            Tok::Keyword(crate::lexer::Kw::Instanceof) => Some((8, false)),
            Tok::Punct("<") | Tok::Punct(">") | Tok::Punct("<=") | Tok::Punct(">=") => {
                Some((8, false))
            }
            Tok::Punct("<<") | Tok::Punct(">>") | Tok::Punct(">>>") => Some((9, false)),
            Tok::Punct("+") | Tok::Punct("-") => Some((10, false)),
            Tok::Punct("*") | Tok::Punct("/") | Tok::Punct("%") => Some((11, false)),
            Tok::Punct("**") => Some((12, true)),
            _ => None,
        }
    }

    fn parse_binary_expr(&mut self, min_prec: u8, allow_in: bool) -> PResult<Expr> {
        let mut lhs = self.parse_unary_expr(allow_in)?;
        loop {
            let (prec, right) = match self.bin_prec(&self.cur.tok, allow_in) {
                Some(p) if p.0 >= min_prec => p,
                _ => break,
            };
            let op_tok = self.advance();
            let next_min = if right { prec } else { prec + 1 };
            let rhs = self.parse_binary_expr(next_min, allow_in)?;
            lhs = match &op_tok.tok {
                Tok::Punct(p) => match *p {
                    "??" => Expr::Logical(LogicalOp::Nullish, Box::new(lhs), Box::new(rhs)),
                    "||" => Expr::Logical(LogicalOp::Or, Box::new(lhs), Box::new(rhs)),
                    "&&" => Expr::Logical(LogicalOp::And, Box::new(lhs), Box::new(rhs)),
                    "**" => Expr::Binary(BinOp::Pow, Box::new(lhs), Box::new(rhs)),
                    "+" => Expr::Binary(BinOp::Add, Box::new(lhs), Box::new(rhs)),
                    "-" => Expr::Binary(BinOp::Sub, Box::new(lhs), Box::new(rhs)),
                    "*" => Expr::Binary(BinOp::Mul, Box::new(lhs), Box::new(rhs)),
                    "/" => Expr::Binary(BinOp::Div, Box::new(lhs), Box::new(rhs)),
                    "%" => Expr::Binary(BinOp::Mod, Box::new(lhs), Box::new(rhs)),
                    "&" => Expr::Binary(BinOp::BitAnd, Box::new(lhs), Box::new(rhs)),
                    "|" => Expr::Binary(BinOp::BitOr, Box::new(lhs), Box::new(rhs)),
                    "^" => Expr::Binary(BinOp::BitXor, Box::new(lhs), Box::new(rhs)),
                    "<<" => Expr::Binary(BinOp::Shl, Box::new(lhs), Box::new(rhs)),
                    ">>" => Expr::Binary(BinOp::Shr, Box::new(lhs), Box::new(rhs)),
                    ">>>" => Expr::Binary(BinOp::UShr, Box::new(lhs), Box::new(rhs)),
                    "<" => Expr::Binary(BinOp::Lt, Box::new(lhs), Box::new(rhs)),
                    ">" => Expr::Binary(BinOp::Gt, Box::new(lhs), Box::new(rhs)),
                    "<=" => Expr::Binary(BinOp::Le, Box::new(lhs), Box::new(rhs)),
                    ">=" => Expr::Binary(BinOp::Ge, Box::new(lhs), Box::new(rhs)),
                    "==" => Expr::Binary(BinOp::Eq, Box::new(lhs), Box::new(rhs)),
                    "!=" => Expr::Binary(BinOp::Ne, Box::new(lhs), Box::new(rhs)),
                    "===" => Expr::Binary(BinOp::StrictEq, Box::new(lhs), Box::new(rhs)),
                    "!==" => Expr::Binary(BinOp::StrictNe, Box::new(lhs), Box::new(rhs)),
                    _ => unreachable!("{:?}", p),
                },
                Tok::Keyword(crate::lexer::Kw::In) => {
                    Expr::Binary(BinOp::In, Box::new(lhs), Box::new(rhs))
                }
                Tok::Keyword(crate::lexer::Kw::Instanceof) => {
                    Expr::Binary(BinOp::InstanceOf, Box::new(lhs), Box::new(rhs))
                }
                t => unreachable!("{:?}", t),
            };
        }
        Ok(lhs)
    }

    fn parse_unary_expr(&mut self, allow_in: bool) -> PResult<Expr> {
        let op = match &self.cur.tok {
            Tok::Punct("!") => Some(UnaryOp::Not),
            Tok::Punct("~") => Some(UnaryOp::BitNot),
            Tok::Punct("+") => Some(UnaryOp::Plus),
            Tok::Punct("-") => Some(UnaryOp::Neg),
            Tok::Keyword(crate::lexer::Kw::Typeof) => Some(UnaryOp::Typeof),
            Tok::Keyword(crate::lexer::Kw::Void) => Some(UnaryOp::Void),
            Tok::Keyword(crate::lexer::Kw::Delete) => Some(UnaryOp::Delete),
            _ => None,
        };
        if let Some(op) = op {
            self.advance();
            let target = self.parse_unary_expr(allow_in)?;
            return Ok(Expr::Unary(op, Box::new(target)));
        }
        if self.is_punct("++") || self.is_punct("--") {
            let inc = self.is_punct("++");
            self.advance();
            let target = self.parse_unary_expr(allow_in)?;
            return Ok(Expr::Update {
                op: if inc { UpdateOp::Inc } else { UpdateOp::Dec },
                target: Box::new(target),
                prefix: true,
            });
        }
        if self.is_kw(crate::lexer::Kw::Await) && self.lex.flags.in_async {
            self.advance();
            let arg = self.parse_unary_expr(allow_in)?;
            return Ok(Expr::Await(Box::new(arg)));
        }

        self.parse_postfix_expr(allow_in)
    }

    fn parse_postfix_expr(&mut self, _allow_in: bool) -> PResult<Expr> {
        let expr = self.parse_lhs_expr()?;
        if (self.is_punct("++") || self.is_punct("--")) && !self.cur.had_newline {
            let inc = self.is_punct("++");
            self.advance();
            return Ok(Expr::Update {
                op: if inc { UpdateOp::Inc } else { UpdateOp::Dec },
                target: Box::new(expr),
                prefix: false,
            });
        }
        Ok(expr)
    }

    /// Member/call/new expressions + tagged templates.
    fn parse_lhs_expr(&mut self) -> PResult<Expr> {
        if self.eat_kw(crate::lexer::Kw::New) {
            if self.eat_punct(".") {
                let name = self.expect_ident()?;
                if name == "target" {
                    return Ok(Expr::Ident("new.target".to_string()));
                }
                return self.err("expected new.target");
            }
            let callee = self.parse_member_no_call()?;
            let args = if self.is_punct("(") {
                self.parse_args()?
            } else {
                Vec::new()
            };
            let new_expr = Expr::New(Box::new(callee), args);
            return self.parse_member_tail(new_expr, false);
        }
        let primary = self.parse_primary_expr()?;
        self.parse_member_tail(primary, false)
    }

    /// Member expression without call arguments (for `new` callee).
    fn parse_member_no_call(&mut self) -> PResult<Expr> {
        let mut base = if self.eat_kw(crate::lexer::Kw::New) {
            let inner = self.parse_member_no_call()?;
            let args = if self.is_punct("(") {
                self.parse_args()?
            } else {
                Vec::new()
            };
            Expr::New(Box::new(inner), args)
        } else {
            self.parse_primary_expr()?
        };
        loop {
            if self.is_punct(".") {
                self.advance();
                let prop = self.parse_member_prop()?;
                base = Expr::Member {
                    obj: Box::new(base),
                    prop,
                    optional: false,
                };
            } else if self.is_punct("[") {
                self.advance();
                let e = self.parse_expression()?;
                self.expect_punct("]")?;
                base = Expr::Member {
                    obj: Box::new(base),
                    prop: MemberProp::Computed(Box::new(e)),
                    optional: false,
                };
            } else {
                break;
            }
        }
        Ok(base)
    }

    /// Continue a member/call chain, handling optional chaining groups.
    fn parse_member_tail(&mut self, mut base: Expr, mut in_opt_chain: bool) -> PResult<Expr> {
        let mut links: Vec<ChainLink> = Vec::new();
        loop {
            if self.is_punct("?.") {
                self.advance();
                in_opt_chain = true;
                if self.is_punct("(") {
                    let args = self.parse_args()?;
                    links.push(ChainLink::Call {
                        args,
                        optional: true,
                    });
                    continue;
                }
                let prop = self.parse_member_prop()?;
                links.push(ChainLink::Member {
                    prop,
                    optional: true,
                });
                continue;
            }
            if self.is_punct(".") {
                self.advance();
                let prop = self.parse_member_prop()?;
                if in_opt_chain {
                    links.push(ChainLink::Member {
                        prop,
                        optional: false,
                    });
                } else {
                    base = Expr::Member {
                        obj: Box::new(base),
                        prop,
                        optional: false,
                    };
                }
                continue;
            }
            if self.is_punct("[") {
                self.advance();
                let e = self.parse_expression()?;
                self.expect_punct("]")?;
                let prop = MemberProp::Computed(Box::new(e));
                if in_opt_chain {
                    links.push(ChainLink::Member {
                        prop,
                        optional: false,
                    });
                } else {
                    base = Expr::Member {
                        obj: Box::new(base),
                        prop,
                        optional: false,
                    };
                }
                continue;
            }
            if self.is_punct("(") {
                let args = self.parse_args()?;
                if in_opt_chain {
                    links.push(ChainLink::Call {
                        args,
                        optional: false,
                    });
                } else {
                    base = Expr::Call {
                        callee: Box::new(base),
                        args,
                        optional: false,
                    };
                }
                continue;
            }
            // tagged template
            if matches!(self.cur.tok, Tok::TemplateHead(_) | Tok::TemplateNoSub(_)) {
                if in_opt_chain {
                    return self.err("tagged template in optional chain not supported");
                }
                let parts = self.parse_template_from_head()?;
                base = Expr::TaggedTemplate {
                    tag: Box::new(base),
                    parts,
                };
                continue;
            }
            break;
        }
        if in_opt_chain {
            Ok(Expr::OptChain {
                base: Box::new(base),
                links,
            })
        } else {
            Ok(base)
        }
    }

    fn parse_member_prop(&mut self) -> PResult<MemberProp> {
        match self.cur.tok.clone() {
            Tok::Ident(s) => {
                self.advance();
                Ok(MemberProp::Ident(s))
            }
            Tok::Keyword(k) => {
                let s = kw_to_str(k);
                self.advance();
                Ok(MemberProp::Ident(s))
            }
            Tok::Hash(s) => {
                self.advance();
                Ok(MemberProp::Private(s))
            }
            Tok::Punct("[") => {
                self.advance();
                let e = self.parse_expression()?;
                self.expect_punct("]")?;
                Ok(MemberProp::Computed(Box::new(e)))
            }
            t => self.err(format!("invalid property access, found {:?}", t)),
        }
    }

    fn parse_args(&mut self) -> PResult<Vec<Arg>> {
        self.expect_punct("(")?;
        let mut args = Vec::new();
        loop {
            if self.eat_punct(")") {
                break;
            }
            if self.is_ellipsis() {
                self.advance();
                args.push(Arg::Spread(self.parse_assignment_expr()?));
            } else {
                args.push(Arg::Normal(self.parse_assignment_expr()?));
            }
            if !self.eat_punct(",") {
                self.expect_punct(")")?;
                break;
            }
        }
        Ok(args)
    }

    fn parse_primary_expr(&mut self) -> PResult<Expr> {
        match self.cur.tok.clone() {
            Tok::Ident(s) => {
                self.advance();
                Ok(Expr::Ident(s))
            }
            Tok::Keyword(crate::lexer::Kw::Function) => {
                let f = self.parse_function_decl(true)?;
                Ok(Expr::Function(Box::new(f)))
            }
            Tok::Keyword(crate::lexer::Kw::Async) => {
                if self.peek_is_kw(crate::lexer::Kw::Function) {
                    let f = self.parse_function_decl(true)?;
                    return Ok(Expr::Function(Box::new(f)));
                }
                self.advance();
                Ok(Expr::Ident("async".to_string()))
            }
            Tok::Keyword(crate::lexer::Kw::Class) => {
                let c = self.parse_class_decl(true)?;
                Ok(Expr::Class(Box::new(c)))
            }
            Tok::Keyword(crate::lexer::Kw::This) => {
                self.advance();
                Ok(Expr::This)
            }
            Tok::Keyword(crate::lexer::Kw::Super) => {
                self.advance();
                Ok(Expr::Ident("__super__".to_string()))
            }
            Tok::Keyword(crate::lexer::Kw::Null) => {
                self.advance();
                Ok(Expr::Null)
            }
            Tok::Keyword(crate::lexer::Kw::True) => {
                self.advance();
                Ok(Expr::Bool(true))
            }
            Tok::Keyword(crate::lexer::Kw::False) => {
                self.advance();
                Ok(Expr::Bool(false))
            }
            Tok::Keyword(crate::lexer::Kw::Import) => {
                self.advance();
                // import.meta / dynamic import (unsupported) — treat as ident
                if self.eat_punct(".") {
                    let name = self.expect_ident()?;
                    if name == "meta" {
                        return Ok(Expr::Ident("import.meta".to_string()));
                    }
                    return self.err("unsupported import expression");
                }
                Ok(Expr::Ident("import".to_string()))
            }
            Tok::Keyword(k) => {
                // contextual keywords usable as identifiers
                self.advance();
                Ok(Expr::Ident(kw_to_str(k)))
            }
            Tok::Num(n) => {
                self.advance();
                Ok(Expr::Number(n))
            }
            Tok::Str(s) => {
                self.advance();
                Ok(Expr::String(s))
            }
            Tok::Regex { pattern, flags } => {
                self.advance();
                Ok(Expr::Regex { pattern, flags })
            }
            Tok::TemplateHead(_) | Tok::TemplateNoSub(_) => {
                let parts = self.parse_template_from_head()?;
                Ok(Expr::Template(parts))
            }
            Tok::Punct("(") => {
                self.advance();
                let e = self.parse_expression()?;
                self.expect_punct(")")?;
                Ok(e)
            }
            Tok::Punct("[") => {
                self.advance();
                let mut elems = Vec::new();
                loop {
                    if self.eat_punct("]") {
                        break;
                    }
                    if self.is_punct(",") {
                        self.advance();
                        elems.push(None);
                        continue;
                    }
                    if self.is_ellipsis() {
                        self.advance();
                        elems.push(Some(Expr::Spread(Box::new(self.parse_assignment_expr()?))));
                    } else {
                        elems.push(Some(self.parse_assignment_expr()?));
                    }
                    if !self.eat_punct(",") {
                        self.expect_punct("]")?;
                        break;
                    }
                }
                Ok(Expr::Array(elems))
            }
            Tok::Punct("{") => self.parse_object_literal(),
            Tok::Hash(s) => {
                self.advance();
                Ok(Expr::Ident(format!("#{}", s)))
            }
            Tok::Eof => self.err("unexpected end of input"),
            t => self.err(format!("unexpected token {:?}", t)),
        }
    }

    fn parse_object_literal(&mut self) -> PResult<Expr> {
        self.advance(); // {
        let mut props = Vec::new();
        loop {
            if self.eat_punct("}") {
                break;
            }
            if self.is_ellipsis() {
                self.advance();
                let e = self.parse_assignment_expr()?;
                props.push(PropDef {
                    kind: PropKind::Spread,
                    key: PropKeyInfo::None,
                    value: e,
                });
            } else {
                let p = self.parse_prop_def()?;
                props.push(p);
            }
            if !self.eat_punct(",") {
                self.expect_punct("}")?;
                break;
            }
        }
        Ok(Expr::Object(props))
    }

    fn parse_prop_def(&mut self) -> PResult<PropDef> {
        let mut is_async = false;
        let mut kind = PropKind::Value;
        let mut is_generator = false;
        loop {
            if self.is_kw(crate::lexer::Kw::Async)
                && !self.peek_is_punct(":")
                && !self.peek_is_punct("(")
                && !self.peek_is_punct(",")
                && !self.peek_is_punct("}")
                && !self.peek_is_punct("=")
            {
                self.advance();
                is_async = true;
                continue;
            }
            if self.is_punct("*") {
                self.advance();
                is_generator = true;
                continue;
            }
            if self.is_kw(crate::lexer::Kw::Get)
                && !self.peek_is_punct(":")
                && !self.peek_is_punct("(")
                && !self.peek_is_punct(",")
                && !self.peek_is_punct("}")
                && !self.peek_is_punct("=")
            {
                self.advance();
                kind = PropKind::Getter;
                continue;
            }
            if self.is_kw(crate::lexer::Kw::Set)
                && !self.peek_is_punct(":")
                && !self.peek_is_punct("(")
                && !self.peek_is_punct(",")
                && !self.peek_is_punct("}")
                && !self.peek_is_punct("=")
            {
                self.advance();
                kind = PropKind::Setter;
                continue;
            }
            break;
        }

        // key
        let key = if self.is_punct("[") {
            self.advance();
            let e = self.parse_assignment_expr()?;
            self.expect_punct("]")?;
            PropKeyInfo::Computed(e)
        } else {
            match self.cur.tok.clone() {
                Tok::Ident(s) => {
                    self.advance();
                    PropKeyInfo::Str(s)
                }
                Tok::Keyword(k) => {
                    let s = kw_to_str(k);
                    self.advance();
                    PropKeyInfo::Str(s)
                }
                Tok::Str(s) => {
                    self.advance();
                    PropKeyInfo::StrLit(s)
                }
                Tok::Num(n) => {
                    self.advance();
                    PropKeyInfo::Num(n)
                }
                t => return self.err(format!("invalid property key, found {:?}", t)),
            }
        };

        // method? (getters/setters also have `(` after the name, so only
        // plain values become shorthand methods)
        if self.is_punct("(") && matches!(kind, PropKind::Value) {
            let params = self.parse_params()?;
            let body = self.parse_function_body()?;
            return Ok(PropDef {
                kind: PropKind::Method,
                key,
                value: Expr::Function(Box::new(FuncDecl {
                    name: String::new(),
                    params,
                    body,
                    is_async,
                    is_generator,
                })),
            });
        }

        match kind {
            PropKind::Getter => {
                let params = self.parse_params()?;
                let body = self.parse_function_body()?;
                return Ok(PropDef {
                    kind: PropKind::Getter,
                    key,
                    value: Expr::Function(Box::new(FuncDecl {
                        name: String::new(),
                        params,
                        body,
                        is_async,
                        is_generator,
                    })),
                });
            }
            PropKind::Setter => {
                let params = self.parse_params()?;
                if params.len() != 1 {
                    return self.err("setter must have exactly one parameter");
                }
                let body = self.parse_function_body()?;
                return Ok(PropDef {
                    kind: PropKind::Setter,
                    key,
                    value: Expr::Function(Box::new(FuncDecl {
                        name: String::new(),
                        params,
                        body,
                        is_async,
                        is_generator,
                    })),
                });
            }
            _ => {}
        }

        // shorthand or normal
        match key {
            PropKeyInfo::Str(name) => {
                if self.eat_punct(":") {
                    let v = self.parse_assignment_expr()?;
                    Ok(PropDef {
                        kind: PropKind::Value,
                        key: PropKeyInfo::Str(name),
                        value: v,
                    })
                } else if self.eat_punct("=") {
                    // {a = 1} — valid only in destructuring; encoded so
                    // expr_to_pattern can convert it
                    let init = self.parse_assignment_expr()?;
                    Ok(PropDef {
                        kind: PropKind::Value,
                        key: PropKeyInfo::Str(name.clone()),
                        value: Expr::Assign(
                            AssignOp::Eq,
                            Box::new(Expr::Ident(name.clone())),
                            Box::new(init),
                        ),
                    })
                } else {
                    Ok(PropDef {
                        kind: PropKind::Shorthand,
                        key: PropKeyInfo::Str(name.clone()),
                        value: Expr::Ident(name),
                    })
                }
            }
            k => {
                self.expect_punct(":")?;
                let v = self.parse_assignment_expr()?;
                Ok(PropDef {
                    kind: PropKind::Value,
                    key: k,
                    value: v,
                })
            }
        }
    }

    fn parse_template_from_head(&mut self) -> PResult<Vec<TplPart>> {
        let mut parts = Vec::new();
        let first = self.advance();
        match first.tok {
            Tok::TemplateNoSub(s) => {
                parts.push(TplPart::Lit(s));
                return Ok(parts);
            }
            Tok::TemplateHead(s) => parts.push(TplPart::Lit(s)),
            _ => return self.err("expected template literal"),
        }
        loop {
            // expression — must not peek past the closing `}`
            let e = self.parse_expression()?;
            parts.push(TplPart::Expr(e));
            debug_assert!(self.is_punct("}") && self.peeked.is_none());
            // `}` is already consumed by the lexer; resume template lexing
            let t = self.lex.resume_template()?;
            self.cur = t;
            match self.cur.tok.clone() {
                Tok::TemplateTail(s) => {
                    parts.push(TplPart::Lit(s));
                    self.advance();
                    return Ok(parts);
                }
                Tok::TemplateMiddle(s) => {
                    parts.push(TplPart::Lit(s));
                    // move to the expression after `${`
                    self.advance();
                }
                _ => return self.err("bad template literal continuation"),
            }
        }
    }
}

// -- expression → pattern conversion (for-in/of heads) ----------------------

fn expr_to_pattern(e: Expr) -> PResult<Pattern> {
    match e {
        Expr::Ident(name) => Ok(Pattern::Ident(name)),
        Expr::Assign(AssignOp::Eq, target, init) => Ok(Pattern::Assign(
            Box::new(expr_to_pattern(*target)?),
            *init,
        )),
        Expr::Array(elems) => {
            let total = elems.len();
            let mut out = Vec::new();
            let mut rest = None;
            for (i, el) in elems.into_iter().enumerate() {
                match el {
                    None => out.push(None),
                    Some(Expr::Spread(inner)) => {
                        if i + 1 != total {
                            return Err(JsError::syntax("rest element must be last"));
                        }
                        rest = Some(Box::new(expr_to_pattern(*inner)?));
                    }
                    Some(el) => out.push(Some(expr_to_pattern(el)?)),
                }
            }
            Ok(Pattern::Array(out, rest))
        }
        Expr::Object(props) => {
            let mut out = Vec::new();
            let mut rest = None;
            for p in props {
                match p.kind {
                    PropKind::Spread => {
                        rest = Some(Box::new(expr_to_pattern(p.value)?));
                    }
                    PropKind::Value | PropKind::Shorthand => {
                        let key = match p.key {
                            PropKeyInfo::Str(s) => PatPropKey::Shorthand(s),
                            PropKeyInfo::StrLit(s) => PatPropKey::Static(s.to_string_lossy()),
                            PropKeyInfo::Num(n) => {
                                PatPropKey::Static(crate::builtins::number::number_to_string(n))
                            }
                            PropKeyInfo::Computed(e) => PatPropKey::Computed(e),
                            PropKeyInfo::None => unreachable!(),
                        };
                        let value = expr_to_pattern(p.value)?;
                        out.push(ObjPatProp { key, value });
                    }
                    _ => return Err(JsError::syntax("invalid pattern property")),
                }
            }
            Ok(Pattern::Object(out, rest))
        }
        other => Err(JsError::syntax(&format!(
            "invalid assignment target in for-of/in: {:?}",
            other
        ))),
    }
}

fn kw_to_str(k: crate::lexer::Kw) -> String {
    format!("{:?}", k).to_lowercase()
}
