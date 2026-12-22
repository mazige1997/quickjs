//! String builtin (js_string.c equivalent) + string iterators.

use crate::error::JsResult;
use crate::realm::Context;
use crate::value::*;
use std::rc::Rc;

fn this_string(ctx: &mut Context, this: &Value) -> JsResult<JsString> {
    match this {
        Value::String(s) => Ok(s.clone()),
        Value::Object(o) => {
            let pv = o
                .borrow()
                .props
                .get(&PropKey::from_str("primitiveValue"))
                .map(|p| p.value.clone());
            match pv {
                Some(Value::String(s)) => Ok(s),
                _ => Err(ctx.type_error("String method called on incompatible receiver")),
            }
        }
        other => {
            let s = crate::ops::to_string(ctx, other.clone())?;
            Ok(s)
        }
    }
}

fn uslice(s: &[u16], start: usize, end: usize) -> JsString {
    let end = end.min(s.len());
    let start = start.min(end);
    JsString::from_utf16(s[start..end].to_vec())
}

fn norm_index(i: f64, len: usize, default: f64) -> usize {
    let v = if i.is_nan() {
        default
    } else {
        i.trunc()
    };
    if v < 0.0 {
        ((len as f64) + v).max(0.0) as usize
    } else {
        v.min(len as f64) as usize
    }
}

pub fn make_string_iterator_fn(ctx: &mut Context) -> Value {
    ctx.new_native_fn("[Symbol.iterator]", 0, Rc::new(
        |ctx: &mut Context, this: Value, _args: Vec<Value>| {
            let s = this_string(ctx, &this)?;
            let proto = ctx.intrinsics.string_iter_proto.clone();
            let o = Obj::ordinary(Some(proto), ClassTag::Object);
            let pos = Rc::new(std::cell::Cell::new(0usize));
            let next_fn = ctx.new_native_fn("next", 0, Rc::new(
                move |ctx: &mut Context, _t: Value, _a: Vec<Value>| {
                    let i = pos.get();
                    if i >= s.len() {
                        return Ok(Value::Object(crate::ops::create_iter_result(
                            ctx,
                            Value::Undefined,
                            true,
                        )));
                    }
                    // code point iteration
                    let unit = s.char_at(i).unwrap();
                    let ch_len = if (0xD800..0xDC00).contains(&unit)
                        && i + 1 < s.len()
                        && (0xDC00..0xE000).contains(&s.char_at(i + 1).unwrap())
                    {
                        2
                    } else {
                        1
                    };
                    let value =
                        Value::String(uslice(s.units(), i, i + ch_len));
                    pos.set(i + ch_len);
                    Ok(Value::Object(crate::ops::create_iter_result(ctx, value, false)))
                },
            ));
            let iter_proto = ctx.intrinsics.iter_proto.clone();
            let self_fn = crate::builtins::array::make_self_iterator(ctx, iter_proto);
            o.borrow_mut().props.set(
                PropKey::from_str("next"),
                Prop::data(next_fn, true, false, true),
            );
            o.borrow_mut().props.set(
                PropKey::Sym(ctx.well_known.iterator.clone()),
                Prop::data(self_fn, true, false, true),
            );
            Ok(Value::Object(o))
        },
    ))
}

pub fn install(ctx: &mut Context) {
    let proto = ctx.intrinsics.string_proto.clone();
    let ctor = ctx.intrinsics.string_ctor.clone();

    ctor.borrow_mut().slots = Slots::Function(FunctionData {
        name: JsString::from_str("String"),
        length: 1,
        kind: FunctionKind::Native(Rc::new(
            |ctx: &mut Context, _this: Value, args: Vec<Value>| {
                match args.first() {
                    None => Ok(Value::str("")),
                    Some(v) => {
                        let s = crate::ops::to_string(ctx, v.clone())?;
                        Ok(Value::String(s))
                    }
                }
            },
        )),
    });
    ctor.borrow_mut().props.set(
        PropKey::from_str("prototype"),
        Prop::data(Value::Object(proto.clone()), false, false, false),
    );

    // String.fromCharCode
    let from_char_code = ctx.new_native_fn("fromCharCode", 1, Rc::new(
        |_ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let units: Vec<u16> = args
                .iter()
                .map(|v| match v {
                    Value::Number(n) => crate::builtins::number::to_uint32(*n) as u16,
                    _ => 0,
                })
                .collect();
            Ok(Value::String(JsString::from_utf16(units)))
        },
    ));
    ctor.borrow_mut().props.set(
        PropKey::from_str("fromCharCode"),
        Prop::data(from_char_code, true, false, true),
    );

    // String.fromCodePoint
    let from_code_point = ctx.new_native_fn("fromCodePoint", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let mut out = String::new();
            for v in &args {
                let n = crate::ops::to_number(ctx, v.clone())?;
                let cp = n as u32;
                if n.fract() != 0.0 || n < 0.0 || n > 1114111.0 || (0xD800..0xE000).contains(&cp) {
                    return Err(ctx.range_error("Invalid code point"));
                }
                out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
            }
            Ok(Value::str(&out))
        },
    ));
    ctor.borrow_mut().props.set(
        PropKey::from_str("fromCodePoint"),
        Prop::data(from_code_point, true, false, true),
    );

    // String.raw (tagged template helper)
    let raw_fn = ctx.new_native_fn("raw", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let mut out = String::new();
            if let Some(Value::Object(o)) = args.first() {
                let len_v = crate::ops::get_prop(ctx, o, &PropKey::from_str("length"))?;
                let len = crate::ops::to_length(ctx, len_v)? as usize;
                for i in 0..len {
                    let raw = crate::ops::get_prop(
                        ctx,
                        o,
                        &PropKey::from_str("raw"),
                    )?;
                    if let Value::Object(r) = raw {
                        let s = crate::ops::get_prop(
                            ctx,
                            &r,
                            &PropKey::Str(JsString::from_str(&i.to_string())),
                        )?;
                        out.push_str(&crate::ops::to_string(ctx, s)?.to_string_lossy());
                    }
                }
            }
            Ok(Value::str(&out))
        },
    ));
    ctor.borrow_mut().props.set(
        PropKey::from_str("raw"),
        Prop::data(raw_fn, true, false, true),
    );

    macro_rules! method {
        ($ctx:expr, $proto:expr, $name:expr, $arity:expr, $f:expr) => {{
            let f = $ctx.new_native_fn($name, $arity, Rc::new($f));
            $proto.borrow_mut().props.set(
                PropKey::from_str($name),
                Prop::data(f, true, false, true),
            );
        }};
    }

    method!(ctx, proto, "charAt", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let i = match args.first() {
            Some(v) => crate::ops::to_integer_or_infinity(ctx, v.clone())? as usize,
            None => 0,
        };
        match s.char_at(i) {
            Some(u) => Ok(Value::String(JsString::from_utf16(vec![u]))),
            None => Ok(Value::str("")),
        }
    });

    method!(ctx, proto, "charCodeAt", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let i = match args.first() {
            Some(v) => crate::ops::to_integer_or_infinity(ctx, v.clone())? as usize,
            None => 0,
        };
        match s.char_at(i) {
            Some(u) => Ok(Value::int(u as i64)),
            None => Ok(Value::Number(f64::NAN)),
        }
    });

    method!(ctx, proto, "codePointAt", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let i = match args.first() {
            Some(v) => crate::ops::to_integer_or_infinity(ctx, v.clone())? as usize,
            None => 0,
        };
        if i >= s.len() {
            return Ok(Value::Undefined);
        }
        let u1 = s.char_at(i).unwrap();
        if (0xD800..0xDC00).contains(&u1) && i + 1 < s.len() {
            let u2 = s.char_at(i + 1).unwrap();
            if (0xDC00..0xE000).contains(&u2) {
                let cp = 0x10000 + ((u1 as u32 - 0xD800) << 10) + (u2 as u32 - 0xDC00);
                return Ok(Value::int(cp as i64));
            }
        }
        Ok(Value::int(u1 as i64))
    });

    method!(ctx, proto, "at", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let len = s.len() as i64;
        let idx = match args.first() {
            Some(v) => crate::ops::to_integer_or_infinity(ctx, v.clone())? as i64,
            None => return Ok(Value::Undefined),
        };
        let real = if idx < 0 { len + idx } else { idx };
        if real < 0 || real >= len {
            return Ok(Value::Undefined);
        }
        Ok(Value::String(JsString::from_utf16(vec![s.char_at(real as usize).unwrap()])))
    });

    method!(ctx, proto, "concat", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let mut out = s;
        for a in args {
            let part = crate::ops::to_string(ctx, a)?;
            out = out.concat(&part);
        }
        Ok(Value::String(out))
    });

    method!(ctx, proto, "indexOf", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let needle = match args.first() {
            Some(v) => crate::ops::to_string(ctx, v.clone())?,
            None => JsString::from_str("undefined"),
        };
        let from = match args.get(1) {
            Some(v) => crate::ops::to_integer_or_infinity(ctx, v.clone())? as usize,
            None => 0,
        };
        let hay = s.units();
        let nd = needle.units();
        if nd.is_empty() {
            return Ok(Value::int(from.min(hay.len()) as i64));
        }
        let mut i = from;
        while i + nd.len() <= hay.len() {
            if hay[i..i + nd.len()] == *nd {
                return Ok(Value::int(i as i64));
            }
            i += 1;
        }
        Ok(Value::int(-1))
    });

    method!(ctx, proto, "lastIndexOf", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let needle = match args.first() {
            Some(v) => crate::ops::to_string(ctx, v.clone())?,
            None => JsString::from_str("undefined"),
        };
        let hay = s.units();
        let nd = needle.units();
        if nd.is_empty() {
            return Ok(Value::int(hay.len() as i64));
        }
        if nd.len() > hay.len() {
            return Ok(Value::int(-1));
        }
        let mut i = hay.len() - nd.len();
        loop {
            if hay[i..i + nd.len()] == *nd {
                return Ok(Value::int(i as i64));
            }
            if i == 0 {
                break;
            }
            i -= 1;
        }
        Ok(Value::int(-1))
    });

    method!(ctx, proto, "includes", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let needle = crate::ops::to_string(ctx, args.first().cloned().unwrap_or(Value::Undefined))?;
        let hay = s.to_string_lossy();
        Ok(Value::Bool(hay.contains(&needle.to_string_lossy())))
    });

    method!(ctx, proto, "startsWith", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let needle = crate::ops::to_string(ctx, args.first().cloned().unwrap_or(Value::Undefined))?;
        let pos = match args.get(1) {
            Some(v) => crate::ops::to_integer_or_infinity(ctx, v.clone())? as usize,
            None => 0,
        };
        Ok(Value::Bool(s.to_string_lossy()[pos.min(s.len())..].starts_with(&needle.to_string_lossy())))
    });

    method!(ctx, proto, "endsWith", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let needle = crate::ops::to_string(ctx, args.first().cloned().unwrap_or(Value::Undefined))?;
        let end = match args.get(1) {
            Some(v) => crate::ops::to_integer_or_infinity(ctx, v.clone())? as usize,
            None => s.len(),
        };
        Ok(Value::Bool(s
            .units()
            .get(..end.min(s.len()))
            .map(|u| u.ends_with(needle.units()))
            .unwrap_or(false)))
    });

    method!(ctx, proto, "slice", 2, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let len = s.len() as f64;
        let start = match args.first() {
            Some(v) => crate::ops::to_integer_or_infinity(ctx, v.clone())?,
            None => 0.0,
        };
        let end = match args.get(1) {
            Some(v) => crate::ops::to_integer_or_infinity(ctx, v.clone())?,
            None => len,
        };
        let st = norm_index(start, s.len(), 0.0);
        let en = norm_index(end, s.len(), len);
        Ok(Value::String(uslice(s.units(), st, en)))
    });

    method!(ctx, proto, "substring", 2, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let len = s.len();
        let clamp = |v: f64| -> usize {
            if v.is_nan() || v < 0.0 {
                0
            } else {
                v.min(len as f64) as usize
            }
        };
        let a = match args.first() {
            Some(v) => clamp(crate::ops::to_number(ctx, v.clone())?),
            None => 0,
        };
        let b = match args.get(1) {
            Some(v) => clamp(crate::ops::to_number(ctx, v.clone())?),
            None => len,
        };
        let (st, en) = if a > b { (b, a) } else { (a, b) };
        Ok(Value::String(uslice(s.units(), st, en)))
    });

    method!(ctx, proto, "substr", 2, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let len = s.len();
        let start = match args.first() {
            Some(v) => crate::ops::to_integer_or_infinity(ctx, v.clone())?,
            None => 0.0,
        };
        let st = if start < 0.0 {
            ((len as f64) + start).max(0.0) as usize
        } else {
            start.min(len as f64) as usize
        };
        let count = match args.get(1) {
            Some(v) => crate::ops::to_integer_or_infinity(ctx, v.clone())?.max(0.0) as usize,
            None => len - st,
        };
        Ok(Value::String(uslice(s.units(), st, st + count)))
    });

    method!(ctx, proto, "toUpperCase", 0, |ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        Ok(Value::str(&s.to_string_lossy().to_uppercase()))
    });
    method!(ctx, proto, "toLowerCase", 0, |ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        Ok(Value::str(&s.to_string_lossy().to_lowercase()))
    });
    method!(ctx, proto, "toLocaleUpperCase", 0, |ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        Ok(Value::str(&s.to_string_lossy().to_uppercase()))
    });
    method!(ctx, proto, "toLocaleLowerCase", 0, |ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        Ok(Value::str(&s.to_string_lossy().to_lowercase()))
    });

    method!(ctx, proto, "trim", 0, |ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        Ok(Value::str(crate::builtins::number::js_trim(&s.to_string_lossy())))
    });
    method!(ctx, proto, "trimStart", 0, |ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let t = s.to_string_lossy();
        let start = t.len() - t.trim_start_matches(crate::builtins::number::js_trim_char).len();
        Ok(Value::String(uslice(s.units(), start, s.len())))
    });
    method!(ctx, proto, "trimEnd", 0, |ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let t = s.to_string_lossy();
        let end = t.trim_end_matches(crate::builtins::number::js_trim_char).len();
        Ok(Value::String(uslice(s.units(), 0, end)))
    });

    method!(ctx, proto, "repeat", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let n = match args.first() {
            Some(v) => crate::ops::to_integer_or_infinity(ctx, v.clone())?,
            None => return Err(ctx.type_error("repeat count required")),
        };
        if n < 0.0 || n.is_infinite() {
            return Err(ctx.range_error("Invalid count value"));
        }
        let base = s.to_string_lossy();
        let mut out = String::new();
        for _ in 0..(n as usize) {
            out.push_str(&base);
        }
        Ok(Value::str(&out))
    });

    method!(ctx, proto, "padStart", 2, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let target = match args.first() {
            Some(v) => crate::ops::to_length(ctx, v.clone())? as usize,
            None => return Ok(Value::String(s)),
        };
        let pad = match args.get(1) {
            Some(v) if !v.is_undefined() => crate::ops::to_string(ctx, v.clone())?.to_string_lossy(),
            _ => " ".to_string(),
        };
        let cur = s.to_string_lossy();
        if cur.len() >= target || pad.is_empty() {
            return Ok(Value::String(s));
        }
        let need = target - cur.chars().count();
        let mut out = String::new();
        let pc: Vec<char> = pad.chars().collect();
        for i in 0..need {
            out.push(pc[i % pc.len()]);
        }
        out.push_str(&cur);
        Ok(Value::str(&out))
    });

    method!(ctx, proto, "padEnd", 2, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let target = match args.first() {
            Some(v) => crate::ops::to_length(ctx, v.clone())? as usize,
            None => return Ok(Value::String(s)),
        };
        let pad = match args.get(1) {
            Some(v) if !v.is_undefined() => crate::ops::to_string(ctx, v.clone())?.to_string_lossy(),
            _ => " ".to_string(),
        };
        let cur = s.to_string_lossy();
        if cur.chars().count() >= target || pad.is_empty() {
            return Ok(Value::String(s));
        }
        let mut out = cur.clone();
        let pc: Vec<char> = pad.chars().collect();
        let need = target - cur.chars().count();
        for i in 0..need {
            out.push(pc[i % pc.len()]);
        }
        Ok(Value::str(&out))
    });

    method!(ctx, proto, "split", 2, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let limit = match args.get(1) {
            Some(v) if !v.is_undefined() => crate::ops::to_length(ctx, v.clone())? as usize,
            _ => usize::MAX,
        };
        let sep = args.first().cloned().unwrap_or(Value::Undefined);
        if sep.is_undefined() {
            return Ok(Value::Object(ctx.new_array(vec![Value::String(s)])));
        }
        // regex separator?
        if let Value::Object(o) = &sep {
            if o.borrow().class == ClassTag::RegExp {
                return crate::builtins::regexp::regexp_split(ctx, o, &s, limit);
            }
        }
        let sep_s = crate::ops::to_string(ctx, sep)?.to_string_lossy();
        if sep_s.is_empty() {
            let items: Vec<Value> = s
                .units()
                .chunks(1)
                .take(limit)
                .map(|c| Value::String(JsString::from_utf16(c.to_vec())))
                .collect();
            return Ok(Value::Object(ctx.new_array(items)));
        }
        let hay = s.to_string_lossy();
        let items: Vec<Value> = if hay.is_empty() {
            vec![]
        } else {
            hay.split(sep_s.as_str()).take(limit).map(|p| Value::str(p)).collect()
        };
        Ok(Value::Object(ctx.new_array(items)))
    });

    method!(ctx, proto, "match", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let re = args.first().cloned().unwrap_or(Value::Undefined);
        let re = coerce_regexp(ctx, re, &s)?;
        if let Value::Object(o) = re {
            return crate::builtins::regexp::regexp_exec_or_match(ctx, &o, &s);
        }
        Ok(Value::Null)
    });

    method!(ctx, proto, "matchAll", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let re = args.first().cloned().unwrap_or(Value::Undefined);
        let re = coerce_regexp(ctx, re, &s)?;
        if let Value::Object(o) = re {
            return crate::builtins::regexp::regexp_match_all(ctx, &o, &s);
        }
        Ok(Value::Null)
    });

    method!(ctx, proto, "search", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let re = args.first().cloned().unwrap_or(Value::Undefined);
        let re = coerce_regexp(ctx, re, &s)?;
        if let Value::Object(o) = re {
            return crate::builtins::regexp::regexp_search(ctx, &o, &s);
        }
        Ok(Value::int(-1))
    });

    method!(ctx, proto, "replace", 2, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let pat = args.first().cloned().unwrap_or(Value::Undefined);
        let rep = args.get(1).cloned().unwrap_or(Value::Undefined);
        if let Value::Object(o) = &pat {
            if o.borrow().class == ClassTag::RegExp {
                return crate::builtins::regexp::regexp_replace(ctx, o, &s, rep);
            }
        }
        let pat_s = crate::ops::to_string(ctx, pat)?.to_string_lossy();
        let hay = s.to_string_lossy();
        let replaced = match rep {
            Value::Object(_) if rep.is_callable() => {
                if let Some(pos) = hay.find(&pat_s) {
                    if pat_s.is_empty() {
                        return Ok(Value::String(s));
                    }
                    let r = ctx.call_value(rep, Value::Undefined, vec![
                        Value::str(&pat_s),
                        Value::int(char_pos(&hay, pos) as i64),
                        Value::String(s.clone()),
                    ])?;
                    let rs = crate::ops::to_string(ctx, r)?.to_string_lossy();
                    Value::str(&format!("{}{}{}", &hay[..pos], rs, &hay[pos + pat_s.len()..]))
                } else {
                    Value::String(s)
                }
            }
            other => {
                let rs = crate::ops::to_string(ctx, other)?.to_string_lossy();
                if let Some(pos) = hay.find(&pat_s) {
                    if pat_s.is_empty() {
                        return Ok(Value::String(s));
                    }
                    let expanded = expand_dollar(&rs, &pat_s, "", -1, &hay);
                    Value::str(&format!("{}{}{}", &hay[..pos], expanded, &hay[pos + pat_s.len()..]))
                } else {
                    Value::String(s)
                }
            }
        };
        Ok(replaced)
    });

    method!(ctx, proto, "replaceAll", 2, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let pat = args.first().cloned().unwrap_or(Value::Undefined);
        let rep = args.get(1).cloned().unwrap_or(Value::Undefined);
        if let Value::Object(o) = &pat {
            if o.borrow().class == ClassTag::RegExp {
                return crate::builtins::regexp::regexp_replace(ctx, o, &s, rep);
            }
        }
        let pat_s = crate::ops::to_string(ctx, pat)?.to_string_lossy();
        let rep_s = crate::ops::to_string(ctx, rep)?.to_string_lossy();
        let hay = s.to_string_lossy();
        if pat_s.is_empty() {
            return Ok(Value::String(s));
        }
        Ok(Value::str(&hay.replace(&pat_s, &rep_s)))
    });

    method!(ctx, proto, "localeCompare", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        let other = crate::ops::to_string(ctx, args.first().cloned().unwrap_or(Value::Undefined))?;
        let a = s.units();
        let b = other.units();
        Ok(Value::int(match a.cmp(b) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        }))
    });

    method!(ctx, proto, "toString", 0, |ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        Ok(Value::String(s))
    });
    method!(ctx, proto, "valueOf", 0, |ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let s = this_string(ctx, &this)?;
        Ok(Value::String(s))
    });

    // [Symbol.iterator]
    let iter_fn = make_string_iterator_fn(ctx);
    proto.borrow_mut().props.set(
        PropKey::Sym(ctx.well_known.iterator.clone()),
        Prop::data(iter_fn, true, false, true),
    );
}

/// Coerce a match/search/replace pattern argument to a RegExp object.
fn coerce_regexp(ctx: &mut Context, re: Value, s: &JsString) -> JsResult<Value> {
    match re {
        Value::Object(o) if o.borrow().class == ClassTag::RegExp => Ok(Value::Object(o)),
        Value::Undefined => crate::builtins::regexp::create(ctx, "", ""),
        other => {
            let src = crate::ops::to_string(ctx, other)?
                .to_string_lossy()
                .replace('/', "\\/");
            let _ = s;
            crate::builtins::regexp::create(ctx, &src, "")
        }
    }
}

fn char_pos(hay: &str, byte_pos: usize) -> usize {
    hay[..byte_pos].chars().count()
}

/// Expand $1/$&/$`/$' in replacement strings (plain string replace path).
fn expand_dollar(rep: &str, matched: &str, _groups: &str, _pos: i64, hay: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = rep.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '$' && i + 1 < chars.len() {
            match chars[i + 1] {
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
                    // prefix before match (unknown here) — approximate empty
                    i += 2;
                    continue;
                }
                '\'' => {
                    out.push_str(hay);
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}
