//! JSON builtin (js_json.c equivalent).

use crate::error::JsResult;
use crate::realm::Context;
use crate::value::*;
use std::rc::Rc;

pub fn install(ctx: &mut Context) {
    let obj = ctx.intrinsics.json_obj.clone();
    let proto = ctx.intrinsics.object_proto.clone();
    obj.borrow_mut().prototype = Some(proto);

    let parse_fn = ctx.new_native_fn("parse", 2, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let text = match args.first() {
                Some(v) => crate::ops::to_string(ctx, v.clone())?.to_string_lossy(),
                None => return Err(ctx.syntax_error("unexpected end of JSON input")),
            };
            let mut parser = JsonParser { chars: text.chars().collect(), pos: 0 };
            let v = parser
                .parse_value(ctx)
                .map_err(|e| ctx.syntax_error(&e.message))?;
            parser.skip_ws();
            if parser.pos != parser.chars.len() {
                return Err(ctx.syntax_error("Unexpected non-whitespace character after JSON"));
            }
            if let Some(Value::Object(reviver)) = args.get(1) {
                if reviver.borrow().class == ClassTag::Function {
                    let holder = ctx.new_object();
                    holder.borrow_mut().props.set(
                        PropKey::from_str(""),
                        Prop::data(v, true, true, true),
                    );
                    return json_revive(
                        ctx,
                        &holder,
                        Value::str(""),
                        Value::Object(reviver.clone()),
                    );
                }
            }
            Ok(v)
        },
    ));
    obj.borrow_mut().props.set(
        PropKey::from_str("parse"),
        Prop::data(parse_fn, true, false, true),
    );

    let stringify_fn = ctx.new_native_fn("stringify", 3, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let v = args.first().cloned().unwrap_or(Value::Undefined);
            let replacer = args.get(1).cloned();
            let indent = match args.get(2) {
                Some(Value::Number(n)) => {
                    let n = n.floor().max(0.0).min(10.0) as usize;
                    " ".repeat(n)
                }
                Some(Value::String(s)) => {
                    let t = s.to_string_lossy();
                    t.chars().take(10).collect::<String>()
                }
                _ => String::new(),
            };
            // pre-process replacer list
            let replacer_list: Option<Vec<String>> = match &replacer {
                Some(Value::Object(o)) if o.borrow().class == ClassTag::Array => {
                    let mut list = Vec::new();
                    if let Slots::ArrayElements(d) = &o.borrow().slots {
                        for e in d.borrow().iter().flatten() {
                            match e {
                                Value::String(s) => list.push(s.to_string_lossy()),
                                Value::Number(n) => {
                                    list.push(crate::builtins::number::number_to_string(*n))
                                }
                                _ => {}
                            }
                        }
                    }
                    if list.is_empty() {
                        None
                    } else {
                        Some(list)
                    }
                }
                _ => None,
            };
            let mut buf = String::new();
            let mut seen: Vec<usize> = Vec::new();
            match json_write(ctx, &v, &replacer, &replacer_list, &indent, 0, &mut buf, &mut seen)? {
                true => Ok(Value::str(&buf)),
                false => Ok(Value::Undefined),
            }
        },
    ));
    obj.borrow_mut().props.set(
        PropKey::from_str("stringify"),
        Prop::data(stringify_fn, true, false, true),
    );

    obj.borrow_mut().props.set(
        PropKey::Sym(ctx.well_known.to_string_tag.clone()),
        Prop::data(Value::str("JSON"), false, false, true),
    );
}

fn json_revive(ctx: &mut Context, holder: &Obj, key: Value, reviver: Value) -> JsResult<Value> {
    let key_s = crate::ops::to_string(ctx, key)?;
    let val = crate::ops::get_prop(ctx, holder, &PropKey::Str(key_s.clone()))?;
    let val = match &val {
        Value::Object(o) if o.borrow().class == ClassTag::Array => {
            let len = crate::builtins::array::array_length(ctx, o) as usize;
            for i in 0..len {
                let nv = json_revive(ctx, o, Value::int(i as i64), reviver.clone())?;
                if nv.is_undefined() {
                    o.borrow_mut()
                        .props
                        .remove(&PropKey::Str(JsString::from_str(&i.to_string())));
                } else {
                    o.borrow_mut().props.set(
                        PropKey::Str(JsString::from_str(&i.to_string())),
                        Prop::data(nv, true, true, true),
                    );
                }
            }
            val
        }
        Value::Object(o2) => {
            let keys = crate::ops::own_enumerable_string_keys(ctx, o2)?;
            for k in keys {
                let nv = json_revive(ctx, o2, Value::String(k.to_js_string()), reviver.clone())?;
                if nv.is_undefined() {
                    o2.borrow_mut().props.remove(&k);
                } else {
                    o2.borrow_mut().props.set(k, Prop::data(nv, true, true, true));
                }
            }
            val
        }
        _ => val,
    };
    ctx.call_value(reviver, Value::Object(holder.clone()), vec![Value::String(key_s), val])
}

struct JsonParser {
    chars: Vec<char>,
    pos: usize,
}

impl JsonParser {
    fn skip_ws(&mut self) {
        while self.pos < self.chars.len()
            && matches!(self.chars[self.pos], ' ' | '\t' | '\n' | '\r')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn expect(&mut self, c: char) -> Result<(), JsError> {
        if self.peek() == Some(c) {
            self.pos += 1;
            Ok(())
        } else {
            Err(JsError::syntax(&format!(
                "expected '{}' at position {}",
                c, self.pos
            )))
        }
    }

    fn parse_value(&mut self, ctx: &mut Context) -> Result<Value, JsError> {
        self.skip_ws();
        match self.peek() {
            None => Err(JsError::syntax("unexpected end of JSON input")),
            Some('{') => self.parse_object(ctx),
            Some('[') => self.parse_array(ctx),
            Some('"') => Ok(Value::String(self.parse_string()?)),
            Some('t') => self.parse_lit("true", Value::Bool(true), ctx),
            Some('f') => self.parse_lit("false", Value::Bool(false), ctx),
            Some('n') => self.parse_lit("null", Value::Null, ctx),
            Some(_) => self.parse_number(ctx),
        }
    }

    fn parse_lit(&mut self, lit: &str, v: Value, ctx: &mut Context) -> Result<Value, JsError> {
        for c in lit.chars() {
            if self.peek() != Some(c) {
                return Err(JsError::syntax(&format!("invalid literal, expected {}", lit)));
            }
            self.pos += 1;
        }
        let _ = ctx;
        Ok(v)
    }

    fn parse_object(&mut self, ctx: &mut Context) -> Result<Value, JsError> {
        self.expect('{')?;
        let obj = ctx.new_object();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.pos += 1;
            return Ok(Value::Object(obj));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect(':')?;
            let v = self.parse_value(ctx)?;
            obj.borrow_mut().props.set(
                PropKey::Str(key),
                Prop::data(v, true, true, true),
            );
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.pos += 1;
                }
                Some('}') => {
                    self.pos += 1;
                    return Ok(Value::Object(obj));
                }
                _ => return Err(JsError::syntax("expected ',' or '}' in object literal")),
            }
        }
    }

    fn parse_array(&mut self, ctx: &mut Context) -> Result<Value, JsError> {
        self.expect('[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.pos += 1;
            return Ok(Value::Object(ctx.new_array(items)));
        }
        loop {
            let v = self.parse_value(ctx)?;
            items.push(v);
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.pos += 1;
                }
                Some(']') => {
                    self.pos += 1;
                    return Ok(Value::Object(ctx.new_array(items)));
                }
                _ => return Err(JsError::syntax("expected ',' or ']' in array literal")),
            }
        }
    }

    fn parse_string(&mut self) -> Result<JsString, JsError> {
        self.expect('"')?;
        let mut units: Vec<u16> = Vec::new();
        loop {
            match self.chars.get(self.pos) {
                None => return Err(JsError::syntax("unterminated string")),
                Some('"') => {
                    self.pos += 1;
                    return Ok(JsString::from_utf16(units));
                }
                Some('\\') => {
                    self.pos += 1;
                    match self.chars.get(self.pos) {
                        Some('"') => units.push(b'"' as u16),
                        Some('\\') => units.push(b'\\' as u16),
                        Some('/') => units.push(b'/' as u16),
                        Some('b') => units.push(0x0008),
                        Some('f') => units.push(0x000C),
                        Some('n') => units.push(b'\n' as u16),
                        Some('r') => units.push(b'\r' as u16),
                        Some('t') => units.push(b'\t' as u16),
                        Some('u') => {
                            let mut v = 0u32;
                            for _ in 0..4 {
                                self.pos += 1;
                                let c = self
                                    .chars
                                    .get(self.pos)
                                    .and_then(|c| c.to_digit(16))
                                    .ok_or_else(|| JsError::syntax("bad \\u escape"))?;
                                v = v * 16 + c;
                            }
                            units.push(v as u16);
                        }
                        _ => return Err(JsError::syntax("bad escape character")),
                    }
                    self.pos += 1;
                }
                Some(&c) => {
                    let mut buf = [0u16; 2];
                    units.extend_from_slice(c.encode_utf16(&mut buf));
                    self.pos += 1;
                }
            }
        }
    }

    fn parse_number(&mut self, ctx: &mut Context) -> Result<Value, JsError> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.pos += 1;
        }
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.peek() == Some('.') {
            self.pos += 1;
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some('e') | Some('E')) {
            self.pos += 1;
            if matches!(self.peek(), Some('+') | Some('-')) {
                self.pos += 1;
            }
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        let s: String = self.chars[start..self.pos].iter().collect();
        let n: f64 = s.parse().map_err(|_| JsError::syntax(&format!("invalid number '{}'", s)))?;
        let _ = ctx;
        Ok(Value::Number(n))
    }
}

/// JSON.stringify writer. Returns false when the value should be omitted.
#[allow(clippy::too_many_arguments)]
fn json_write(
    ctx: &mut Context,
    v: &Value,
    replacer: &Option<Value>,
    replacer_list: &Option<Vec<String>>,
    indent: &str,
    depth: usize,
    buf: &mut String,
    seen: &mut Vec<usize>,
) -> JsResult<bool> {
    // toJSON hook
    if let Value::Object(o) = v {
        let toj = crate::ops::get_prop(ctx, o, &PropKey::from_str("toJSON"))?;
        if toj.is_callable() {
            let key = if o.borrow().class == ClassTag::Array {
                Value::Undefined
            } else {
                Value::Undefined
            };
            let converted = ctx.call_value(toj, v.clone(), vec![key])?;
            return json_write(ctx, &converted, replacer, replacer_list, indent, depth, buf, seen);
        }
    }
    let v = match v {
        // callable or undefined/null at top level → undefined
        v if v.is_callable() => return Ok(false),
        other => other.clone(),
    };
    let mut pushed_ptr: Option<usize> = None;
    if let Value::Object(o) = &v {
        let ptr = std::rc::Rc::as_ptr(&o.0) as usize;
        if seen.contains(&ptr) {
            return Err(ctx.type_error("Converting circular structure to JSON"));
        }
        seen.push(ptr);
        pushed_ptr = Some(ptr);
    }
    let newline = if indent.is_empty() { "" } else { "\n" };
    let pad = indent.repeat(depth);
    let pad_inner = indent.repeat(depth + 1);
    match v {
        Value::Null => buf.push_str("null"),
        Value::Bool(b) => buf.push_str(if b { "true" } else { "false" }),
        Value::Number(n) => {
            if n.is_finite() {
                buf.push_str(&crate::builtins::number::number_to_string(n));
            } else {
                buf.push_str("null");
            }
        }
        Value::String(s) => buf.push_str(&json_quote(&s)),
        Value::Object(o) => {
            let is_array = o.borrow().class == ClassTag::Array;
            if is_array {
                let len = crate::builtins::array::array_length(ctx, &o) as usize;
                if len == 0 {
                    buf.push_str("[]");
                    return Ok(true);
                }
                buf.push('[');
                for i in 0..len {
                    if i > 0 {
                        buf.push(',');
                    }
                    buf.push_str(newline);
                    buf.push_str(&pad_inner);
                    let item = crate::ops::get_prop(
                        ctx,
                        &o,
                        &PropKey::Str(JsString::from_str(&i.to_string())),
                    )?;
                    let wrote =
                        json_write(ctx, &item, replacer, replacer_list, indent, depth + 1, buf, seen)?;
                    if !wrote {
                        // replace trailing with null
                        let trim_len = buf.trim_end_matches(['\n', '\t', ' ']).len();
                        buf.truncate(trim_len);
                        buf.push_str("null");
                    }
                }
                buf.push_str(newline);
                buf.push_str(&pad);
                buf.push(']');
            } else {
                // collect keys
                let keys: Vec<String> = match replacer_list {
                    Some(list) => list
                        .iter()
                        .filter(|k| {
                            let p = o.borrow().props.get(&PropKey::from_str(k)).cloned();
                            p.map(|p| p.enumerable).unwrap_or(false)
                        })
                        .cloned()
                        .collect(),
                    None => crate::ops::own_enumerable_string_keys(ctx, &o)?
                        .into_iter()
                        .map(|k| k.to_js_string().to_string_lossy())
                        .collect(),
                };
                let filtered: Vec<String> = match replacer {
                    Some(Value::Object(f)) if f.borrow().class == ClassTag::Function => {
                        let mut out = Vec::new();
                        for k in keys {
                            let pv = crate::ops::get_prop(ctx, &o, &PropKey::from_str(&k))?;
                            let r = ctx.call_value(
                                Value::Object(f.clone()),
                                Value::Object(o.clone()),
                                vec![Value::str(&k), pv],
                            )?;
                            if !r.is_undefined() {
                                out.push(k);
                            }
                        }
                        out
                    }
                    _ => keys,
                };
                if filtered.is_empty() {
                    buf.push_str("{}");
                    return Ok(true);
                }
                buf.push('{');
                let mut first = true;
                for k in filtered {
                    let item = crate::ops::get_prop(ctx, &o, &PropKey::from_str(&k))?;
                    let mut tmp = String::new();
                    let wrote =
                        json_write(ctx, &item, replacer, replacer_list, indent, depth + 1, &mut tmp, seen)?;
                    if !wrote || tmp == "undefined" {
                        continue;
                    }
                    if !first {
                        buf.push(',');
                    }
                    first = false;
                    buf.push_str(newline);
                    buf.push_str(&pad_inner);
                    buf.push_str(&json_quote(&JsString::from_str(&k)));
                    buf.push(':');
                    if !indent.is_empty() {
                        buf.push(' ');
                    }
                    buf.push_str(&tmp);
                }
                if first {
                    buf.push_str("{}");
                    return Ok(true);
                }
                buf.push_str(newline);
                buf.push_str(&pad);
                buf.push('}');
            }
        }
        _ => {
            if let Some(ptr) = pushed_ptr {
                seen.retain(|p| *p != ptr);
            }
            return Ok(false);
        }
    }
    if let Some(ptr) = pushed_ptr {
        seen.retain(|p| *p != ptr);
    }
    Ok(true)
}

fn json_quote(s: &JsString) -> String {
    let mut out = String::from("\"");
    let decoded = crate::builtins::array::string_code_points(s);
    for c in decoded {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

use crate::error::JsError;
