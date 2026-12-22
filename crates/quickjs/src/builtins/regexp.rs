//! RegExp builtin with an embedded backtracking regex engine
//! (mirrors quickjs's libregexp.c functionality subset).

use crate::error::{JsError, JsResult};
use crate::realm::Context;
use crate::value::*;
use std::cell::RefCell;
use std::rc::Rc;

// ---------------------------------------------------------------------------
// Program representation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ClassSpec {
    negated: bool,
    ranges: Vec<(char, char)>,
    digit: bool,
    word: bool,
    space: bool,
    neg_digit: bool,
    neg_word: bool,
    neg_space: bool,
}

impl ClassSpec {
    fn matches(&self, c: char, icase: bool) -> bool {
        let hit = |cc: char| -> bool {
            self.ranges.iter().any(|(a, b)| cc >= *a && cc <= *b)
                || (self.digit && cc.is_ascii_digit())
                || (self.word && (cc.is_alphanumeric() || cc == '_'))
                || (self.space && cc.is_whitespace())
        };
        let neg_hit = |cc: char| -> bool {
            (self.neg_digit && !cc.is_ascii_digit())
                || (self.neg_word && !(cc.is_alphanumeric() || cc == '_'))
                || (self.neg_space && !cc.is_whitespace())
        };
        let mut m = hit(c) || neg_hit(c);
        if !m && icase {
            for alt in case_variants(c) {
                if hit(alt) || neg_hit(alt) {
                    m = true;
                    break;
                }
            }
        }
        m != self.negated
    }
}

#[derive(Debug, Clone)]
enum Inst {
    Char(char, bool), // char, icase
    Class(Rc<ClassSpec>, bool),
    Any(bool), // dotall
    Split(usize, usize),
    Jump(usize),
    Save(usize),
    AssertStart(bool),
    AssertEnd(bool),
    WordBoundary(bool),
    Backref(usize, bool),
    /// zero-width lookahead: match nested program at current position
    LookAssert(Rc<Program>, bool /*negated*/),
    Match,
}

#[derive(Debug, Clone, Default)]
pub struct Program {
    pub code: Vec<Inst>,
    pub n_groups: usize,
    pub icase: bool,
    pub multiline: bool,
    pub dotall: bool,
    pub sticky: bool,
    pub global: bool,
}

// ---------------------------------------------------------------------------
// AST
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Node {
    Empty,
    Char(char),
    Any,
    Class(Rc<ClassSpec>),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat { node: Box<Node>, min: u32, max: Option<u32>, greedy: bool },
    Group { idx: Option<usize>, node: Box<Node> },
    Backref(usize),
    Start,
    End,
    WordB(bool),
    Lookahead { node: Box<Node>, neg: bool },
}

// ---------------------------------------------------------------------------
// Regex parser
// ---------------------------------------------------------------------------

struct RxParser {
    chars: Vec<char>,
    pos: usize,
    n_groups: usize,
}

impl RxParser {
    fn new(pattern: &str) -> RxParser {
        RxParser {
            chars: pattern.chars().collect(),
            pos: 0,
            n_groups: 0,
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
        if c.is_some() {
            self.pos += 1;
        }
        c
    }

    fn parse(&mut self) -> Result<Node, JsError> {
        let node = self.parse_alt()?;
        if self.pos != self.chars.len() {
            return Err(JsError::syntax("unmatched ')' in regular expression"));
        }
        Ok(node)
    }

    fn parse_alt(&mut self) -> Result<Node, JsError> {
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some('|') {
            self.bump();
            branches.push(self.parse_concat()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap())
        } else {
            Ok(Node::Alt(branches))
        }
    }

    fn parse_concat(&mut self) -> Result<Node, JsError> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.parse_atom()?;
            let atom = self.parse_quantifier(atom)?;
            items.push(atom);
        }
        if items.is_empty() {
            Ok(Node::Empty)
        } else if items.len() == 1 {
            Ok(items.pop().unwrap())
        } else {
            Ok(Node::Concat(items))
        }
    }

    fn parse_quantifier(&mut self, atom: Node) -> Result<Node, JsError> {
        let (min, max) = match self.peek() {
            Some('*') => {
                self.bump();
                (0, None)
            }
            Some('+') => {
                self.bump();
                (1, None)
            }
            Some('?') => {
                self.bump();
                (0, Some(1))
            }
            Some('{') => {
                let save = self.pos;
                self.bump();
                let mut n_str = String::new();
                while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                    n_str.push(self.bump().unwrap());
                }
                if n_str.is_empty() {
                    self.pos = save;
                    return Ok(atom);
                }
                let n: u32 = n_str.parse().map_err(|_| JsError::syntax("invalid quantifier"))?;
                match self.peek() {
                    Some('}') => {
                        self.bump();
                        (n, Some(n))
                    }
                    Some(',') => {
                        self.bump();
                        let mut m_str = String::new();
                        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                            m_str.push(self.bump().unwrap());
                        }
                        if self.peek() != Some('}') {
                            self.pos = save;
                            return Ok(atom);
                        }
                        self.bump();
                        if m_str.is_empty() {
                            (n, None)
                        } else {
                            let m: u32 = m_str
                                .parse()
                                .map_err(|_| JsError::syntax("invalid quantifier"))?;
                            if m < n {
                                return Err(JsError::syntax("numbers out of order in {} quantifier"));
                            }
                            (n, Some(m))
                        }
                    }
                    _ => {
                        self.pos = save;
                        return Ok(atom);
                    }
                }
            }
            _ => return Ok(atom),
        };
        let greedy = if self.peek() == Some('?') {
            self.bump();
            false
        } else {
            true
        };
        Ok(Node::Repeat {
            node: Box::new(atom),
            min,
            max,
            greedy,
        })
    }

    fn parse_atom(&mut self) -> Result<Node, JsError> {
        match self.peek() {
            Some('(') => {
                self.bump();
                if self.peek() == Some('?') {
                    self.bump();
                    match self.peek() {
                        Some(':') => {
                            self.bump();
                            let inner = self.parse_alt()?;
                            self.expect_rparen()?;
                            Ok(Node::Group { idx: None, node: Box::new(inner) })
                        }
                        Some('=') => {
                            self.bump();
                            let inner = self.parse_alt()?;
                            self.expect_rparen()?;
                            Ok(Node::Lookahead { node: Box::new(inner), neg: false })
                        }
                        Some('!') => {
                            self.bump();
                            let inner = self.parse_alt()?;
                            self.expect_rparen()?;
                            Ok(Node::Lookahead { node: Box::new(inner), neg: true })
                        }
                        Some('<') if matches!(self.peek2(), Some('=') | Some('!')) => {
                            Err(JsError::syntax("lookbehind not supported"))
                        }
                        Some('<') => Err(JsError::syntax("named capture groups not supported")),
                        _ => Err(JsError::syntax("invalid group")),
                    }
                } else {
                    self.n_groups += 1;
                    let idx = self.n_groups;
                    let inner = self.parse_alt()?;
                    self.expect_rparen()?;
                    Ok(Node::Group { idx: Some(idx), node: Box::new(inner) })
                }
            }
            Some('[') => self.parse_class(),
            Some('.') => {
                self.bump();
                Ok(Node::Any)
            }
            Some('^') => {
                self.bump();
                Ok(Node::Start)
            }
            Some('$') => {
                self.bump();
                Ok(Node::End)
            }
            Some('\\') => {
                self.bump();
                self.parse_escape_atom()
            }
            Some(c) => {
                self.bump();
                Ok(Node::Char(c))
            }
            None => Err(JsError::syntax("unexpected end of pattern")),
        }
    }

    fn expect_rparen(&mut self) -> Result<(), JsError> {
        if self.peek() == Some(')') {
            self.bump();
            Ok(())
        } else {
            Err(JsError::syntax("unterminated group"))
        }
    }

    fn parse_escape_atom(&mut self) -> Result<Node, JsError> {
        match self.bump() {
            None => Err(JsError::syntax("pattern escape at end")),
            Some('d') => Ok(Node::Class(Rc::new(shorthand(true, ShorthandKind::Digit, false)))),
            Some('D') => Ok(Node::Class(Rc::new(shorthand(false, ShorthandKind::Digit, true)))),
            Some('w') => Ok(Node::Class(Rc::new(shorthand(true, ShorthandKind::Word, false)))),
            Some('W') => Ok(Node::Class(Rc::new(shorthand(false, ShorthandKind::Word, true)))),
            Some('s') => Ok(Node::Class(Rc::new(shorthand(true, ShorthandKind::Space, false)))),
            Some('S') => Ok(Node::Class(Rc::new(shorthand(false, ShorthandKind::Space, true)))),
            Some('b') => Ok(Node::WordB(false)),
            Some('B') => Ok(Node::WordB(true)),
            Some('n') => Ok(Node::Char('\n')),
            Some('r') => Ok(Node::Char('\r')),
            Some('t') => Ok(Node::Char('\t')),
            Some('f') => Ok(Node::Char('\u{0C}')),
            Some('v') => Ok(Node::Char('\u{0B}')),
            Some('0') => Ok(Node::Char('\0')),
            Some('u') => {
                if self.peek() == Some('{') {
                    self.bump();
                    let mut v = 0u32;
                    while matches!(self.peek(), Some(c) if c.is_ascii_hexdigit()) {
                        v = v * 16 + self.bump().unwrap().to_digit(16).unwrap();
                    }
                    if self.peek() != Some('}') {
                        return Err(JsError::syntax("invalid unicode escape"));
                    }
                    self.bump();
                    Ok(Node::Char(char::from_u32(v).ok_or_else(|| JsError::syntax("bad code point"))?))
                } else {
                    let mut v = 0u32;
                    for _ in 0..4 {
                        let c = self
                            .bump()
                            .and_then(|c| c.to_digit(16))
                            .ok_or_else(|| JsError::syntax("bad \\u"))?;
                        v = v * 16 + c;
                    }
                    Ok(Node::Char(char::from_u32(v).unwrap_or('\u{FFFD}')))
                }
            }
            Some('x') => {
                let mut v = 0u32;
                for _ in 0..2 {
                    let c = self
                        .bump()
                        .and_then(|c| c.to_digit(16))
                        .ok_or_else(|| JsError::syntax("bad \\x"))?;
                    v = v * 16 + c;
                }
                Ok(Node::Char(char::from_u32(v).unwrap_or('\u{FFFD}')))
            }
            Some(c) if c.is_ascii_digit() && c != '0' => {
                let mut n = c.to_digit(10).unwrap() as usize;
                while matches!(self.peek(), Some(c2) if c2.is_ascii_digit() && c2 != '0') {
                    let nn = n * 10 + self.bump().unwrap().to_digit(10).unwrap() as usize;
                    if nn > self.n_groups {
                        break;
                    }
                    n = nn;
                    if n > 99 {
                        break;
                    }
                }
                Ok(Node::Backref(n))
            }
            Some(c) => Ok(Node::Char(c)),
        }
    }

    fn parse_class(&mut self) -> Result<Node, JsError> {
        self.bump(); // '['
        let negated = if self.peek() == Some('^') {
            self.bump();
            true
        } else {
            false
        };
        let mut spec = ClassSpec {
            negated,
            ranges: Vec::new(),
            digit: false,
            word: false,
            space: false,
            neg_digit: false,
            neg_word: false,
            neg_space: false,
        };
        let mut first = true;
        loop {
            let c = match self.peek() {
                None => return Err(JsError::syntax("unterminated character class")),
                Some(']') if !first => {
                    self.bump();
                    break;
                }
                Some(c) => {
                    self.bump();
                    c
                }
            };
            first = false;
            let lo = if c == '\\' {
                match self.bump() {
                    None => return Err(JsError::syntax("bad escape in class")),
                    Some('d') => {
                        spec.digit = true;
                        continue;
                    }
                    Some('D') => {
                        spec.neg_digit = true;
                        continue;
                    }
                    Some('w') => {
                        spec.word = true;
                        continue;
                    }
                    Some('W') => {
                        spec.neg_word = true;
                        continue;
                    }
                    Some('s') => {
                        spec.space = true;
                        continue;
                    }
                    Some('S') => {
                        spec.neg_space = true;
                        continue;
                    }
                    Some('b') => '\u{08}',
                    Some('n') => '\n',
                    Some('r') => '\r',
                    Some('t') => '\t',
                    Some('f') => '\u{0C}',
                    Some('v') => '\u{0B}',
                    Some('u') => self.read_hex(4)?,
                    Some('x') => self.read_hex(2)?,
                    Some(c2) => c2,
                }
            } else {
                c
            };
            if self.peek() == Some('-') && self.peek2().is_some() && self.peek2() != Some(']') {
                self.bump(); // '-'
                let c2raw = self.bump().unwrap();
                let hi = if c2raw == '\\' {
                    match self.bump() {
                        Some('n') => '\n',
                        Some('r') => '\r',
                        Some('t') => '\t',
                        Some('u') => self.read_hex(4)?,
                        Some('x') => self.read_hex(2)?,
                        Some(c3) => c3,
                        None => return Err(JsError::syntax("bad escape in class")),
                    }
                } else {
                    c2raw
                };
                if hi < lo {
                    return Err(JsError::syntax("range out of order in character class"));
                }
                spec.ranges.push((lo, hi));
            } else {
                spec.ranges.push((lo, lo));
            }
        }
        Ok(Node::Class(Rc::new(spec)))
    }

    fn read_hex(&mut self, n: usize) -> Result<char, JsError> {
        let mut v = 0u32;
        for _ in 0..n {
            let c = self
                .bump()
                .and_then(|c| c.to_digit(16))
                .ok_or_else(|| JsError::syntax("bad hex escape"))?;
            v = v * 16 + c;
        }
        Ok(char::from_u32(v).unwrap_or('\u{FFFD}'))
    }
}

#[derive(Clone, Copy)]
enum ShorthandKind {
    Digit,
    Word,
    Space,
}

fn shorthand(pos: bool, kind: ShorthandKind, neg: bool) -> ClassSpec {
    let (d, w, s) = match kind {
        ShorthandKind::Digit => (true, false, false),
        ShorthandKind::Word => (false, true, false),
        ShorthandKind::Space => (false, false, true),
    };
    let ranges = if pos && matches!(kind, ShorthandKind::Space) {
        vec![('\t', '\r'), (' ', ' ')]
    } else {
        Vec::new()
    };
    ClassSpec {
        negated: neg,
        ranges,
        digit: d && pos,
        word: w && pos,
        space: s && pos,
        neg_digit: d && neg,
        neg_word: w && neg,
        neg_space: s && neg,
    }
}

// ---------------------------------------------------------------------------
// Compile AST → program
// ---------------------------------------------------------------------------

struct RxCompiler {
    code: Vec<Inst>,
    icase: bool,
    multiline: bool,
    dotall: bool,
}

fn compile(node: &Node, icase: bool, multiline: bool, dotall: bool, n_groups: usize) -> Program {
    let mut c = RxCompiler {
        code: Vec::new(),
        icase,
        multiline,
        dotall,
    };
    c.emit_node(node);
    c.code.push(Inst::Match);
    Program {
        code: c.code,
        n_groups,
        icase,
        multiline,
        dotall,
        sticky: false,
        global: false,
    }
}

impl RxCompiler {
    fn emit_node(&mut self, node: &Node) {
        match node {
            Node::Empty => {}
            Node::Char(c) => self.code.push(Inst::Char(*c, self.icase)),
            Node::Any => self.code.push(Inst::Any(self.dotall)),
            Node::Class(spec) => self.code.push(Inst::Class(spec.clone(), self.icase)),
            Node::Concat(items) => {
                for it in items {
                    self.emit_node(it);
                }
            }
            Node::Alt(branches) => {
                let mut jump_ends = Vec::new();
                for (i, b) in branches.iter().enumerate() {
                    if i + 1 < branches.len() {
                        let split_at = self.code.len();
                        self.code.push(Inst::Split(0, 0));
                        let branch_start = self.code.len();
                        self.emit_node(b);
                        let jump_at = self.code.len();
                        self.code.push(Inst::Jump(0));
                        jump_ends.push(jump_at);
                        let next_start = self.code.len();
                        self.code[split_at] = Inst::Split(branch_start, next_start);
                    } else {
                        self.emit_node(b);
                    }
                }
                let end = self.code.len();
                for j in jump_ends {
                    self.code[j] = Inst::Jump(end);
                }
            }
            Node::Repeat { node, min, max, greedy } => {
                self.emit_repeat(node, *min, *max, *greedy);
            }
            Node::Group { idx, node } => {
                if let Some(i) = idx {
                    self.code.push(Inst::Save(2 * i));
                    self.emit_node(node);
                    self.code.push(Inst::Save(2 * i + 1));
                } else {
                    self.emit_node(node);
                }
            }
            Node::Backref(n) => self.code.push(Inst::Backref(*n, self.icase)),
            Node::Start => self.code.push(Inst::AssertStart(self.multiline)),
            Node::End => self.code.push(Inst::AssertEnd(self.multiline)),
            Node::WordB(neg) => self.code.push(Inst::WordBoundary(*neg)),
            Node::Lookahead { node, neg } => {
                let inner = compile(node, self.icase, self.multiline, self.dotall, 0);
                self.code.push(Inst::LookAssert(Rc::new(inner), *neg));
            }
        }
    }

    fn emit_repeat(&mut self, node: &Node, min: u32, max: Option<u32>, greedy: bool) {
        match max {
            None => {
                for _ in 0..min {
                    self.emit_node(node);
                }
                let l1 = self.code.len();
                self.code.push(Inst::Split(0, 0));
                let l2 = self.code.len();
                self.emit_node(node);
                self.code.push(Inst::Jump(l1));
                let l3 = self.code.len();
                self.code[l1] = if greedy {
                    Inst::Split(l2, l3)
                } else {
                    Inst::Split(l3, l2)
                };
            }
            Some(m) => {
                let min_u = min.min(m);
                for _ in 0..min_u {
                    self.emit_node(node);
                }
                let opt = m - min_u;
                let mut splits = Vec::new();
                for _ in 0..opt {
                    let split_at = self.code.len();
                    self.code.push(Inst::Split(0, 0));
                    splits.push(split_at);
                    self.emit_node(node);
                }
                let end = self.code.len();
                for (i, s) in splits.iter().enumerate() {
                    let body_start = s + 1;
                    let skip = if i + 1 < splits.len() { splits[i + 1] } else { end };
                    self.code[*s] = if greedy {
                        Inst::Split(body_start, skip)
                    } else {
                        Inst::Split(skip, body_start)
                    };
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Backtracking VM
// ---------------------------------------------------------------------------

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn exec(prog: &Program, input: &[char], start_pos: usize) -> Option<(usize, usize, Vec<Option<(usize, usize)>>)> {
    let mut stack: Vec<(usize, usize, usize)> = Vec::new(); // (pc, pos, undo_len)
    let mut saves: Vec<Option<usize>> = vec![None; (prog.n_groups + 1).max(1) * 2];
    let mut undo: Vec<(usize, Option<usize>)> = Vec::new();
    let mut pc = 0usize;
    let mut pos = start_pos;
    saves[0] = Some(start_pos);

    let mut steps: u64 = 0;
    loop {
        steps += 1;
        if steps > 2_000_000 {
            return None; // bail out on pathological backtracking
        }
        let inst = prog.code.get(pc)?;
        let ok = match inst {
            Inst::Char(c, icase) => {
                if pos < input.len() {
                    let ic = input[pos];
                    let matches = if *icase {
                        case_variants(*c).iter().any(|cv| case_variants(ic).contains(cv))
                    } else {
                        ic == *c
                    };
                    if matches {
                        pos += 1;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
            Inst::Class(spec, icase) => {
                if pos < input.len() && spec.matches(input[pos], *icase) {
                    pos += 1;
                    true
                } else {
                    false
                }
            }
            Inst::Any(dotall) => {
                if pos < input.len() && (*dotall || input[pos] != '\n') {
                    pos += 1;
                    true
                } else {
                    false
                }
            }
            Inst::Split(a, b) => {
                stack.push((*b, pos, undo.len()));
                pc = *a;
                continue;
            }
            Inst::Jump(t) => {
                pc = *t;
                continue;
            }
            Inst::Save(slot) => {
                undo.push((*slot, saves[*slot]));
                saves[*slot] = Some(pos);
                true
            }
            Inst::AssertStart(ml) => {
                pos == 0 || (*ml && pos > 0 && input[pos - 1] == '\n')
            }
            Inst::AssertEnd(ml) => {
                pos == input.len() || (*ml && input[pos] == '\n')
            }
            Inst::WordBoundary(neg) => {
                let before = pos > 0 && is_word(input[pos - 1]);
                let after = pos < input.len() && is_word(input[pos]);
                (before != after) != *neg
            }
            Inst::Backref(n, icase) => {
                match (saves.get(2 * n).copied().flatten(), saves.get(2 * n + 1).copied().flatten()) {
                    (Some(s), Some(e)) if s <= e => {
                        let len = e - s;
                        if pos + len <= input.len() {
                            let seg = &input[pos..pos + len];
                            let seg2 = &input[s..e];
                            let equal = if *icase {
                                seg.iter().zip(seg2.iter()).all(|(a, b)| {
                                    case_variants(*a).iter().any(|v| case_variants(*b).contains(v))
                                })
                            } else {
                                seg == seg2
                            };
                            if equal {
                                pos += len;
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    }
                    _ => true, // unset group matches empty
                }
            }
            Inst::LookAssert(inner, neg) => {
                let matched = exec(inner, input, pos).is_some();
                matched != *neg
            }
            Inst::Match => {
                saves[1] = Some(pos); // record the full-match end
                let mut groups = Vec::with_capacity(prog.n_groups + 1);
                for i in 0..=prog.n_groups {
                    let s = saves.get(2 * i).copied().flatten();
                    let e = saves.get(2 * i + 1).copied().flatten();
                    groups.push(match (s, e) {
                        (Some(s), Some(e)) if s <= e => Some((s, e)),
                        _ => None,
                    });
                }
                return Some((start_pos, pos, groups));
            }
        };
        if ok {
            pc += 1;
            continue;
        }
        // backtrack
        loop {
            match stack.pop() {
                None => return None,
                Some((bpc, bpos, ulen)) => {
                    while undo.len() > ulen {
                        if let Some((slot, old)) = undo.pop() {
                            saves[slot] = old;
                        }
                    }
                    pc = bpc;
                    pos = bpos;
                    break;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Public API on RegExp objects
// ---------------------------------------------------------------------------

fn get_program(ctx: &mut Context, re: &Obj) -> JsResult<(Program, f64)> {
    let prog = match &re.borrow().slots {
        Slots::RegExp(d) => d.program.clone(),
        _ => return Err(ctx.type_error("not a RegExp")),
    };
    let last = crate::ops::get_prop(ctx, re, &PropKey::from_str("lastIndex"))?;
    let n = crate::ops::to_number(ctx, last)?.max(0.0);
    Ok((prog, n))
}

fn set_last_index(ctx: &mut Context, re: &Obj, n: f64) -> JsResult<()> {
    crate::ops::set_value(
        ctx,
        Value::Object(re.clone()),
        PropKey::from_str("lastIndex"),
        Value::Number(n),
    )
}

fn to_chars(s: &JsString) -> Vec<char> {
    char::decode_utf16(s.units().iter().copied())
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .collect()
}

/// Code points of the subject, cached per regex for repeated exec loops.
fn cached_chars(re: &Obj, s: &JsString) -> Rc<Vec<char>> {
    {
        let b = re.borrow();
        if let Slots::RegExp(d) = &b.slots {
            if let Some((last, chars)) = d.subject_cache.borrow().as_ref() {
                if last.strict_equals(s) {
                    return chars.clone();
                }
            }
        }
    }
    let chars = Rc::new(to_chars(s));
    if let Slots::RegExp(d) = &mut re.borrow_mut().slots {
        *d.subject_cache.borrow_mut() = Some((s.clone(), chars.clone()));
    }
    chars
}


pub fn create(ctx: &mut Context, source: &str, flags: &str) -> JsResult<Value> {
    let icase = flags.contains('i');
    let multiline = flags.contains('m');
    let dotall = flags.contains('s');
    let global = flags.contains('g');
    let sticky = flags.contains('y');
    let unicode = flags.contains('u');

    let mut parser = RxParser::new(source);
    let ast = parser.parse().map_err(|e| ctx.syntax_error(&e.message))?;
    let mut prog = compile(&ast, icase, multiline, dotall, parser.n_groups);
    prog.global = global;
    prog.sticky = sticky;

    let re = Obj::ordinary(Some(ctx.intrinsics.regexp_proto.clone()), ClassTag::RegExp);
    re.borrow_mut().slots = Slots::RegExp(RegExpData {
        source: JsString::from_str(source),
        flags: JsString::from_str(flags),
        program: prog,
        subject_cache: RefCell::new(None),
    });
    re.borrow_mut().props.set(
        PropKey::from_str("lastIndex"),
        Prop::data(Value::int(0), true, false, false),
    );
    re.borrow_mut().props.set(
        PropKey::from_str("source"),
        Prop::data(Value::str(source), false, false, false),
    );
    re.borrow_mut().props.set(
        PropKey::from_str("flags"),
        Prop::data(Value::str(flags), false, false, false),
    );
    for (name, val) in [
        ("global", global),
        ("ignoreCase", icase),
        ("multiline", multiline),
        ("dotAll", dotall),
        ("sticky", sticky),
        ("unicode", unicode),
    ] {
        re.borrow_mut().props.set(
            PropKey::from_str(name),
            Prop::data(Value::Bool(val), false, false, false),
        );
    }
    Ok(Value::Object(re))
}


pub fn regexp_exec(ctx: &mut Context, re: &Obj, s: &JsString) -> JsResult<Option<Obj>> {
    let (prog, last) = get_program(ctx, re)?;
    let chars = cached_chars(re, s);
    let from = if prog.global || prog.sticky {
        last as usize
    } else {
        0
    };
    if from > chars.len() {
        if prog.global {
            set_last_index(ctx, re, 0.0)?;
        }
        return Ok(None);
    }
    let mut found = None;
    for start in from..=chars.len() {
        if let Some(hit) = exec(&prog, &chars, start) {
            found = Some(hit);
            break;
        }
        if prog.sticky {
            break;
        }
    }
    match found {
        None => {
            if prog.global {
                set_last_index(ctx, re, 0.0)?;
            }
            Ok(None)
        }
        Some((ms, me, groups)) => {
            if prog.global || prog.sticky {
                set_last_index(ctx, re, me as f64)?;
            }
            let arr = build_match_array(ctx, &chars, s, ms, &groups);
            Ok(Some(arr))
        }
    }
}

fn build_match_array(
    ctx: &mut Context,
    chars: &[char],
    input: &JsString,
    ms: usize,
    groups: &[Option<(usize, usize)>],
) -> Obj {
    let arr = ctx.new_array(Vec::new());
    for g in groups {
        let v = match g {
            Some((s, e)) => seg_to_value(chars, *s, *e),
            None => Value::Undefined,
        };
        crate::builtins::array::array_push_pub(ctx, &arr, v);
    }
    arr.borrow_mut().props.set(
        PropKey::from_str("index"),
        Prop::data(Value::int(ms as i64), true, true, true),
    );
    arr.borrow_mut().props.set(
        PropKey::from_str("input"),
        Prop::data(Value::String(input.clone()), true, true, true),
    );
    arr
}

fn seg_to_value(chars: &[char], s: usize, e: usize) -> Value {
    let seg: String = chars[s..e].iter().collect();
    Value::str(&seg)
}

// ---------------------------------------------------------------------------
// String.prototype integration
// ---------------------------------------------------------------------------

pub fn regexp_exec_or_match(ctx: &mut Context, re: &Obj, s: &JsString) -> JsResult<Value> {
    let (prog, _) = get_program(ctx, re)?;
    if prog.global {
        let chars = cached_chars(re, s);
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos <= chars.len() {
            match exec(&prog, &chars, pos) {
                Some((ms, me, _)) => {
                    out.push(seg_to_value(&chars, ms, me));
                    pos = if me == ms { me + 1 } else { me };
                    if out.len() >= 100000 {
                        break;
                    }
                }
                None => break,
            }
        }
        set_last_index(ctx, re, 0.0)?;
        Ok(Value::Object(ctx.new_array(out)))
    } else {
        match regexp_exec(ctx, re, s)? {
            Some(arr) => Ok(Value::Object(arr)),
            None => Ok(Value::Null),
        }
    }
}

pub fn regexp_search(ctx: &mut Context, re: &Obj, s: &JsString) -> JsResult<Value> {
    let (prog, _) = get_program(ctx, re)?;
    let chars = cached_chars(re, s);
    for start in 0..=chars.len() {
        if let Some((ms, _, _)) = exec(&prog, &chars, start) {
            return Ok(Value::int(ms as i64));
        }
    }
    Ok(Value::int(-1))
}

pub fn regexp_match_all(ctx: &mut Context, re: &Obj, s: &JsString) -> JsResult<Value> {
    let (prog, _) = get_program(ctx, re)?;
    let chars = cached_chars(re, s);
    let results = ctx.new_array(Vec::new());
    let mut pos = 0usize;
    while pos <= chars.len() {
        match exec(&prog, &chars, pos) {
            Some((ms, me, groups)) => {
                let arr = build_match_array(ctx, &chars, s, ms, &groups);
                crate::builtins::array::array_push_pub(ctx, &results, Value::Object(arr));
                pos = if me == ms { me + 1 } else { me };
            }
            None => break,
        }
    }
    Ok(Value::Object(results))
}

pub fn regexp_replace(ctx: &mut Context, re: &Obj, s: &JsString, rep: Value) -> JsResult<Value> {
    let (prog, _) = get_program(ctx, re)?;
    let chars = cached_chars(re, s);
    let is_fn = rep.is_callable();
    let rep_s = if is_fn {
        String::new()
    } else {
        crate::ops::to_string(ctx, rep.clone())?.to_string_lossy()
    };
    let mut out = String::new();
    let mut last_end = 0usize;
    let mut pos = 0usize;
    let mut count = 0usize;
    loop {
        if pos > chars.len() {
            break;
        }
        match exec(&prog, &chars, pos) {
            Some((ms, me, groups)) => {
                out.push_str(&chars[last_end..ms].iter().collect::<String>());
                let matched: String = chars[ms..me].iter().collect();
                if is_fn {
                    let mut args = vec![Value::str(&matched)];
                    for g in &groups {
                        let v = match g {
                            Some((gs, ge)) => seg_to_value(&chars, *gs, *ge),
                            None => Value::Undefined,
                        };
                        args.push(v);
                    }
                    args.push(Value::int(ms as i64));
                    args.push(Value::String(s.clone()));
                    let r = ctx.call_value(rep.clone(), Value::Undefined, args)?;
                    out.push_str(&crate::ops::to_string(ctx, r)?.to_string_lossy());
                } else {
                    out.push_str(&expand_replacement(&rep_s, &matched, &groups, &chars, ms));
                }
                last_end = me;
                if me == ms {
                    if me < chars.len() {
                        out.push(chars[me]);
                    }
                    pos = me + 1;
                } else {
                    pos = me;
                }
                count += 1;
                if !prog.global || count >= 100000 {
                    break;
                }
            }
            None => break,
        }
    }
    if last_end < chars.len() {
        out.push_str(&chars[last_end..].iter().collect::<String>());
    }
    Ok(Value::str(&out))
}

fn expand_replacement(
    rep: &str,
    matched: &str,
    groups: &[Option<(usize, usize)>],
    chars: &[char],
    match_start: usize,
) -> String {
    let mut out = String::new();
    let cs: Vec<char> = rep.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        if cs[i] == '$' && i + 1 < cs.len() {
            match cs[i + 1] {
                '$' => {
                    out.push('$');
                    i += 2;
                    continue;
                }
                '&' => {
                    out.push_str(matched);
                    i += 2;
                    continue;
                }
                '`' => {
                    out.push_str(&chars[..match_start].iter().collect::<String>());
                    i += 2;
                    continue;
                }
                '\'' => {
                    let end = match_start + matched.chars().count();
                    out.push_str(&chars[end..].iter().collect::<String>());
                    i += 2;
                    continue;
                }
                d if d.is_ascii_digit() => {
                    let mut n = d.to_digit(10).unwrap() as usize;
                    let mut take = 2;
                    if i + 2 < cs.len() && cs[i + 2].is_ascii_digit() {
                        let n2 = n * 10 + cs[i + 2].to_digit(10).unwrap() as usize;
                        if n2 < groups.len() {
                            n = n2;
                            take = 3;
                        }
                    }
                    if n > 0 && n < groups.len() {
                        if let Some((gs, ge)) = groups[n] {
                            out.push_str(&chars[gs..ge].iter().collect::<String>());
                        }
                        i += take;
                        continue;
                    }
                }
                _ => {}
            }
        }
        out.push(cs[i]);
        i += 1;
    }
    out
}

pub fn regexp_split(ctx: &mut Context, re: &Obj, s: &JsString, limit: usize) -> JsResult<Value> {
    let (prog, _) = get_program(ctx, re)?;
    let chars = cached_chars(re, s);
    let mut items = Vec::new();
    let mut last_end = 0usize;
    let mut pos = 0usize;
    while pos <= chars.len() && items.len() < limit {
        match exec(&prog, &chars, pos) {
            Some((ms, me, groups)) => {
                if ms == me && ms == last_end && pos == last_end {
                    pos = me + 1;
                    continue;
                }
                let seg: String = chars[last_end..ms].iter().collect();
                items.push(Value::str(&seg));
                if items.len() >= limit {
                    break;
                }
                for g in groups.iter().skip(1) {
                    let v = match g {
                        Some((gs, ge)) => seg_to_value(&chars, *gs, *ge),
                        None => Value::Undefined,
                    };
                    items.push(v);
                    if items.len() >= limit {
                        break;
                    }
                }
                last_end = me;
                pos = if me == ms { me + 1 } else { me };
            }
            None => break,
        }
    }
    if items.len() < limit {
        let seg: String = chars[last_end.min(chars.len())..].iter().collect();
        items.push(Value::str(&seg));
    }
    Ok(Value::Object(ctx.new_array(items)))
}

pub fn install(ctx: &mut Context) {
    let proto = ctx.intrinsics.regexp_proto.clone();
    let ctor = ctx.intrinsics.regexp_ctor.clone();

    ctor.borrow_mut().slots = Slots::Function(FunctionData {
        name: JsString::from_str("RegExp"),
        length: 2,
        kind: FunctionKind::Native(Rc::new(
            |ctx: &mut Context, _this: Value, args: Vec<Value>| {
                let (src, flags) = match args.first() {
                    Some(Value::Object(o)) if o.borrow().class == ClassTag::RegExp => {
                        let (s, f) = match &o.borrow().slots {
                            Slots::RegExp(d) => (
                                d.source.to_string_lossy(),
                                match args.get(1) {
                                    Some(v) => {
                                        crate::ops::to_string(ctx, v.clone())?.to_string_lossy()
                                    }
                                    None => d.flags.to_string_lossy(),
                                },
                            ),
                            _ => (String::new(), String::new()),
                        };
                        (s, f)
                    }
                    Some(v) => {
                        let s = crate::ops::to_string(ctx, v.clone())?.to_string_lossy();
                        let f = match args.get(1) {
                            Some(v2) => crate::ops::to_string(ctx, v2.clone())?.to_string_lossy(),
                            None => String::new(),
                        };
                        (s, f)
                    }
                    None => (String::new(), String::new()),
                };
                create(ctx, &src, &flags)
            },
        )),
    });
    ctor.borrow_mut().props.set(
        PropKey::from_str("prototype"),
        Prop::data(Value::Object(proto.clone()), false, false, false),
    );

    let exec_fn = ctx.new_native_fn("exec", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let re = this
                .as_object()
                .ok_or_else(|| ctx.type_error("exec called on non-RegExp"))?;
            let s = crate::ops::to_string(ctx, args.first().cloned().unwrap_or(Value::Undefined))?;
            match regexp_exec(ctx, &re, &s)? {
                Some(arr) => Ok(Value::Object(arr)),
                None => Ok(Value::Null),
            }
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("exec"),
        Prop::data(exec_fn, true, true, true),
    );

    let test_fn = ctx.new_native_fn("test", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let re = this
                .as_object()
                .ok_or_else(|| ctx.type_error("test called on non-RegExp"))?;
            let s = crate::ops::to_string(ctx, args.first().cloned().unwrap_or(Value::Undefined))?;
            Ok(Value::Bool(regexp_exec(ctx, &re, &s)?.is_some()))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("test"),
        Prop::data(test_fn, true, true, true),
    );

    let tostr = ctx.new_native_fn("toString", 0, Rc::new(
        |ctx: &mut Context, this: Value, _args: Vec<Value>| {
            let re = this
                .as_object()
                .ok_or_else(|| ctx.type_error("toString called on non-RegExp"))?;
            let (src, flags) = match &re.borrow().slots {
                Slots::RegExp(d) => (d.source.to_string_lossy(), d.flags.to_string_lossy()),
                _ => (String::new(), String::new()),
            };
            Ok(Value::str(&format!("/{}/{}", src, flags)))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("toString"),
        Prop::data(tostr, true, true, true),
    );

    macro_rules! sym_method {
        ($ctx:expr, $proto:expr, $sym:expr, $name:literal, $f:expr) => {{
            let f = $ctx.new_native_fn($name, 1, Rc::new($f));
            $proto.borrow_mut().props.set(
                PropKey::Sym($sym.clone()),
                Prop::data(f, true, false, true),
            );
        }};
    }

    sym_method!(ctx, proto, ctx_wk_match(ctx), "match", |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let re = this.as_object().ok_or_else(|| ctx.type_error("not a RegExp"))?;
        let s = crate::ops::to_string(ctx, args.first().cloned().unwrap_or(Value::Undefined))?;
        regexp_exec_or_match(ctx, &re, &s)
    });

    sym_method!(ctx, proto, ctx_wk_search(ctx), "search", |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let re = this.as_object().ok_or_else(|| ctx.type_error("not a RegExp"))?;
        let s = crate::ops::to_string(ctx, args.first().cloned().unwrap_or(Value::Undefined))?;
        regexp_search(ctx, &re, &s)
    });

    sym_method!(ctx, proto, ctx_wk_replace(ctx), "replace", |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let re = this.as_object().ok_or_else(|| ctx.type_error("not a RegExp"))?;
        let s = crate::ops::to_string(ctx, args.first().cloned().unwrap_or(Value::Undefined))?;
        let rep = args.get(1).cloned().unwrap_or(Value::Undefined);
        regexp_replace(ctx, &re, &s, rep)
    });

    sym_method!(ctx, proto, ctx_wk_split(ctx), "split", |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let re = this.as_object().ok_or_else(|| ctx.type_error("not a RegExp"))?;
        let s = crate::ops::to_string(ctx, args.first().cloned().unwrap_or(Value::Undefined))?;
        let limit = match args.get(1) {
            Some(v) if !v.is_undefined() => crate::ops::to_length(ctx, v.clone())? as usize,
            _ => usize::MAX,
        };
        regexp_split(ctx, &re, &s, limit)
    });
}

// helpers to fetch well-known symbols through ctx (borrow-friendly)
fn ctx_wk_match(ctx: &mut Context) -> Sym {
    ctx.well_known.match_.clone()
}
fn ctx_wk_search(ctx: &mut Context) -> Sym {
    ctx.well_known.search.clone()
}
fn ctx_wk_replace(ctx: &mut Context) -> Sym {
    ctx.well_known.replace.clone()
}
fn ctx_wk_split(ctx: &mut Context) -> Sym {
    ctx.well_known.split.clone()
}

fn case_variants(c: char) -> Vec<char> {
    let mut v = vec![c];
    if let Some(l) = c.to_lowercase().next() {
        if l != c {
            v.push(l);
        }
    }
    if let Some(u) = c.to_uppercase().next() {
        if u != c {
            v.push(u);
        }
    }
    v
}
