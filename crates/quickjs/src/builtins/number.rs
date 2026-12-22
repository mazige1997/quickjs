//! Number formatting and parsing (js_dtoa / js_atod equivalents).

use crate::error::JsResult;
use crate::realm::Context;
use crate::value::*;
use std::rc::Rc;

pub fn install_number(ctx: &mut Context) {
    let proto = ctx.intrinsics.number_proto.clone();
    let ctor = ctx.intrinsics.number_ctor.clone();

    ctor.borrow_mut().slots = Slots::Function(FunctionData {
        name: JsString::from_str("Number"),
        length: 1,
        kind: FunctionKind::Native(Rc::new(
            |ctx: &mut Context, _this: Value, args: Vec<Value>| match args.first() {
                None => Ok(Value::int(0)),
                Some(v) => {
                    let n = crate::ops::to_number(ctx, v.clone())?;
                    Ok(Value::Number(n))
                }
            },
        )),
    });
    ctor.borrow_mut().props.set(
        PropKey::from_str("prototype"),
        Prop::data(Value::Object(proto.clone()), false, false, false),
    );

    // constants
    for (name, v) in [
        ("MAX_SAFE_INTEGER", 9007199254740991.0),
        ("MIN_SAFE_INTEGER", -9007199254740991.0),
        ("MAX_VALUE", f64::MAX),
        ("MIN_VALUE", 5e-324),
        ("EPSILON", f64::EPSILON),
        ("POSITIVE_INFINITY", f64::INFINITY),
        ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
        ("NaN", f64::NAN),
    ] {
        ctor.borrow_mut().props.set(
            PropKey::from_str(name),
            Prop::data(Value::Number(v), false, false, true),
        );
    }

    // Number.isInteger / isFinite / isNaN / isSafeInteger (static, no coercion)
    macro_rules! smethod {
        ($ctx:expr, $ctor:expr, $name:expr, $arity:expr, $f:expr) => {{
            let f = $ctx.new_native_fn($name, $arity, Rc::new($f));
            $ctor.borrow_mut().props.set(
                PropKey::from_str($name),
                Prop::data(f, true, false, true),
            );
        }};
    }

    smethod!(ctx, ctor, "isInteger", 1, |_ctx: &mut Context, _t: Value, args: Vec<Value>| {
        Ok(Value::Bool(matches!(args.first(), Some(Value::Number(n)) if n.fract() == 0.0 && n.is_finite())))
    });
    smethod!(ctx, ctor, "isFinite", 1, |_ctx: &mut Context, _t: Value, args: Vec<Value>| {
        Ok(Value::Bool(matches!(args.first(), Some(Value::Number(n)) if n.is_finite())))
    });
    smethod!(ctx, ctor, "isNaN", 1, |_ctx: &mut Context, _t: Value, args: Vec<Value>| {
        Ok(Value::Bool(matches!(args.first(), Some(Value::Number(n)) if n.is_nan())))
    });
    smethod!(ctx, ctor, "isSafeInteger", 1, |_ctx: &mut Context, _t: Value, args: Vec<Value>| {
        Ok(Value::Bool(matches!(args.first(), Some(Value::Number(n)) if n.fract() == 0.0 && n.is_finite() && n.abs() <= 9007199254740991.0)))
    });

    // prototype methods
    let tostr = ctx.new_native_fn("toString", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let n = match &this {
                Value::Number(n) => *n,
                Value::Object(o) => {
                    let pv = o.borrow().props.get(&PropKey::from_str("primitiveValue")).map(|p| p.value.clone());
                    match pv {
                        Some(Value::Number(n)) => n,
                        _ => return Err(ctx.type_error("Number.prototype.toString called on non-number")),
                    }
                }
                _ => return Err(ctx.type_error("Number.prototype.toString called on non-number")),
            };
            let radix = match args.first() {
                Some(v) if !v.is_undefined() => crate::ops::to_number(ctx, v.clone())? as u32,
                _ => 10,
            };
            if radix == 10 {
                return Ok(Value::str(&number_to_string(n)));
            }
            if !(2..=36).contains(&radix) {
                return Err(ctx.range_error("toString() radix must be between 2 and 36"));
            }
            if n.is_nan() {
                return Ok(Value::str("NaN"));
            }
            if n.is_infinite() {
                return Ok(Value::str(if n > 0.0 { "Infinity" } else { "-Infinity" }));
            }
            let neg = n < 0.0;
            let mut m = n.abs();
            if m == 0.0 {
                return Ok(Value::str(if neg { "-0" } else { "0" }));
            }
            let mut int_part = m.floor() as u64;
            let mut frac = m - m.floor();
            let mut digits_rev = Vec::new();
            if int_part == 0 {
                digits_rev.push('0');
            }
            while int_part > 0 {
                digits_rev.push(std::char::from_digit((int_part % radix as u64) as u32, radix).unwrap());
                int_part /= radix as u64;
            }
            let mut s: String = digits_rev.into_iter().rev().collect();
            if frac > 0.0 {
                s.push('.');
                let mut count = 0;
                while frac > 0.0 && count < 20 {
                    frac *= radix as f64;
                    let d = frac.floor() as u32;
                    s.push(std::char::from_digit(d.min(radix - 1), radix).unwrap());
                    frac -= d as f64;
                    count += 1;
                }
            }
            Ok(Value::str(&format!("{}{}", if neg { "-" } else { "" }, s)))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("toString"),
        Prop::data(tostr, true, false, true),
    );

    let value_of = ctx.new_native_fn("valueOf", 0, Rc::new(
        |ctx: &mut Context, this: Value, _args: Vec<Value>| {
            match &this {
                Value::Number(n) => Ok(Value::Number(*n)),
                Value::Object(o) => {
                    let pv = o.borrow().props.get(&PropKey::from_str("primitiveValue")).map(|p| p.value.clone());
                    match pv {
                        Some(v) => Ok(v),
                        None => Err(ctx.type_error("Number.prototype.valueOf called on non-number")),
                    }
                }
                _ => Err(ctx.type_error("Number.prototype.valueOf called on non-number")),
            }
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("valueOf"),
        Prop::data(value_of, true, false, true),
    );

    let to_fixed = ctx.new_native_fn("toFixed", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let n = num_of(ctx, &this)?;
            let digits = match args.first() {
                Some(v) if !v.is_undefined() => crate::ops::to_number(ctx, v.clone())? as usize,
                _ => 0,
            };
            if digits > 100 {
                return Err(ctx.range_error("toFixed() digits argument must be between 0 and 100"));
            }
            if n.is_nan() {
                return Ok(Value::str("NaN"));
            }
            if n.abs() >= 1e21 {
                return Ok(Value::str(&number_to_string(n)));
            }
            Ok(Value::str(&format!("{:.*}", digits, n)))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("toFixed"),
        Prop::data(to_fixed, true, false, true),
    );

    let to_precision = ctx.new_native_fn("toPrecision", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let n = num_of(ctx, &this)?;
            match args.first() {
                Some(v) if !v.is_undefined() => {
                    let p = crate::ops::to_number(ctx, v.clone())? as usize;
                    if p < 1 || p > 100 {
                        return Err(ctx.range_error("toPrecision() argument must be between 1 and 100"));
                    }
                    if n.is_nan() {
                        return Ok(Value::str("NaN"));
                    }
                    Ok(Value::str(&format!("{:.*e}", (p as i32 - 1).max(0) as usize, n)))
                }
                _ => Ok(Value::str(&number_to_string(n))),
            }
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("toPrecision"),
        Prop::data(to_precision, true, false, true),
    );

    let _ = (to_int32, to_uint32);
}

fn num_of(ctx: &mut Context, this: &Value) -> JsResult<f64> {
    match this {
        Value::Number(n) => Ok(*n),
        Value::Object(o) => {
            let pv = o.borrow().props.get(&PropKey::from_str("primitiveValue")).map(|p| p.value.clone());
            match pv {
                Some(Value::Number(n)) => Ok(n),
                _ => Err(ctx.type_error("Number method called on non-number")),
            }
        }
        _ => Err(ctx.type_error("Number method called on non-number")),
    }
}

/// Number::toString algorithm (ECMA-262 Number::toString, radix 10).
/// Produces the shortest decimal representation that round-trips,
/// switching to exponential notation outside [1e-7, 1e21).
pub fn number_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".to_string();
    }
    if n == 0.0 {
        return "0".to_string(); // -0 also prints "0"
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }

    let negative = n < 0.0;
    let abs = n.abs();

    // Rust's {:e} gives the shortest round-trip form: "d.ddd±x"
    let sci = format!("{:e}", abs);
    let (mant, exp) = sci.split_once('e').expect("scientific format");
    let exp: i32 = exp.parse().expect("exponent digits");

    // digits without the decimal point, no leading/trailing zeros
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    // value = digits × 10^(n-k)  →  n = exp + 1
    let nn = exp + 1;

    let mut out = String::new();
    if negative {
        out.push('-');
    }

    if nn > 21 || nn <= -6 {
        // exponential notation
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        let e10 = nn - 1;
        if e10 >= 0 {
            out.push('+');
        }
        out.push_str(&e10.to_string());
    } else if nn >= k {
        // integer with trailing zeros
        out.push_str(&digits);
        for _ in 0..(nn - k) {
            out.push('0');
        }
    } else if nn > 0 {
        out.push_str(&digits[..nn as usize]);
        out.push('.');
        out.push_str(&digits[nn as usize..]);
    } else {
        // 0.000ddd
        out.push_str("0.");
        for _ in 0..(-nn) {
            out.push('0');
        }
        out.push_str(&digits);
    }
    out
}

/// JS ToNumber for strings (StringToNumber): trims whitespace, handles
/// 0x/0o/0b prefixes, "Infinity", decimal with optional fraction/exponent.
pub fn string_to_number(s: &str) -> f64 {
    let t = js_trim(s);
    if t.is_empty() {
        return 0.0;
    }
    // sign
    let (sign, body) = match t.as_bytes()[0] {
        b'+' => (1.0, &t[1..]),
        b'-' => (-1.0, &t[1..]),
        _ => (1.0, &t[..]),
    };
    if body == "Infinity" {
        return sign * f64::INFINITY;
    }
    let lower = body.to_ascii_lowercase();
    let stripped = lower.strip_prefix("0x").or_else(|| lower.starts_with("0o").then(|| lower.strip_prefix("0o")).flatten())
        .or_else(|| lower.starts_with("0b").then(|| lower.strip_prefix("0b")).flatten());
    if let Some(radix_body) = stripped {
        let radix = if lower.starts_with("0x") {
            16
        } else if lower.starts_with("0o") {
            8
        } else {
            2
        };
        if radix_body.is_empty() {
            return f64::NAN;
        }
        let mut v: f64 = 0.0;
        for c in radix_body.chars() {
            match c.to_digit(radix) {
                Some(d) => v = v * radix as f64 + d as f64,
                None => return f64::NAN,
            }
        }
        return sign * v;
    }
    // decimal: must match the full grammar
    if parse_decimal(body).is_none() {
        return f64::NAN;
    }
    // Rust's parse accepts the same decimal grammar we validated
    body.parse::<f64>().map(|v| sign * v).unwrap_or(f64::NAN)
}

/// Validate the StrDecimalLiteral grammar (also accepts "Infinity" handled
/// by caller).
fn parse_decimal(s: &str) -> Option<()> {
    let b = s.as_bytes();
    let mut i = 0;
    // integer part
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    // fraction
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start && start > 1 && b[start - 1] == b'.' && start == 2 && i == 2 {
            // "." alone: handled below
        }
        if i == start && (i < 2 || b[i - 1] != b'.') {
            return None; // bare '.' with no digits
        }
    }
    if i == 0 {
        return None; // no digits at all
    }
    // exponent
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
    }
    if i != b.len() {
        return None;
    }
    Some(())
}

/// JS whitespace trim (whitespace + line terminators).
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(js_trim_char)
}

pub fn js_trim_char(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

#[allow(dead_code)]
fn js_trim_unused(s: &str) -> &str {
    s.trim_matches(|c: char| {
        matches!(
            c,
            '\u{0009}'
                | '\u{000A}'
                | '\u{000B}'
                | '\u{000C}'
                | '\u{000D}'
                | '\u{0020}'
                | '\u{00A0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
        )
    })
}

/// ToInt32 (bitwise ops semantics).
pub fn to_int32(n: f64) -> i32 {
    if !n.is_finite() || n == 0.0 {
        return 0;
    }
    let truncated = n.trunc();
    // modulo 2^32, then reinterpret as signed
    let m = truncated.rem_euclid(4294967296.0) as u32;
    m as i32
}

/// ToUint32.
pub fn to_uint32(n: f64) -> u32 {
    if !n.is_finite() || n == 0.0 {
        return 0;
    }
    let truncated = n.trunc();
    truncated.rem_euclid(4294967296.0) as u32
}
