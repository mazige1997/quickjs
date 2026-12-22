//! Date builtin (js_date.c equivalent). UTC-based with local offset support.

use crate::error::JsResult;
use crate::realm::Context;
use crate::value::*;
use std::rc::Rc;

/// Civil date parts (UTC or local).
#[derive(Debug, Clone, Copy)]
struct Parts {
    year: i32,
    month: i32, // 1-12
    day: i32,
    hour: i32,
    min: i32,
    sec: i32,
    ms: i32,
}

fn days_from_civil(y: i32, m: i32, d: i32) -> i64 {
    // Howard Hinnant's algorithm
    let y = if m <= 2 { y - 1 } else { y } as i64;
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = ((m as i64) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + (d as i64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i32, i32, i32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y as i32, m as i32, d as i32)
}

fn parts_from_ms(ms: f64) -> Parts {
    let ms = ms.floor();
    let days = (ms / 86400000.0).floor() as i64;
    let rem = ms - days as f64 * 86400000.0;
    let (year, month, day) = civil_from_days(days);
    Parts {
        year,
        month,
        day,
        hour: (rem / 3600000.0).floor() as i32,
        min: ((rem / 60000.0).floor() as i32) % 60,
        sec: ((rem / 1000.0).floor() as i32) % 60,
        ms: (rem % 1000.0) as i32,
    }
}

fn ms_from_parts(p: &Parts, utc: bool) -> f64 {
    // normalize out-of-range month (JS Date rolls over, e.g. month 12 → next year)
    let mut year = p.year;
    let mut month = p.month;
    let mut day = p.day;
    // roll month into 1..=12 carrying years
    let m0 = month - 1;
    year += m0.div_euclid(12);
    month = m0.rem_euclid(12) + 1;
    // roll day overflow via days arithmetic
    let days = days_from_civil(year, month, 1) + (day - 1) as i64;
    let _ = (day, &p.month, &p.year);
    let ms = days as f64 * 86400000.0
        + p.hour as f64 * 3600000.0
        + p.min as f64 * 60000.0
        + p.sec as f64 * 1000.0
        + p.ms as f64;
    if utc {
        ms
    } else {
        ms - local_tz_offset_ms(ms)
    }
}

/// Local timezone offset in ms for a UTC timestamp (positive west of UTC per
/// JS getTimezoneOffset semantics — here we return UTC−local).
fn local_tz_offset_ms(utc_ms: f64) -> f64 {
    #[cfg(unix)]
    {
        // use libc-free approach: parse `TZ` is complex; use std time zones via
        // the `TZ` env fallback — approximating with UTC on minimal targets.
        let _ = utc_ms;
        0.0
    }
    #[cfg(not(unix))]
    {
        let _ = utc_ms;
        0.0
    }
}

fn local_offset_minutes() -> f64 {
    // std::time doesn't expose TZ without libs; support via env override
    if let Ok(tz) = std::env::var("QJS_TZ_OFFSET_MIN") {
        if let Ok(m) = tz.parse::<f64>() {
            return m;
        }
    }
    0.0
}

fn date_of(ctx: &mut Context, this: &Value) -> JsResult<f64> {
    match this {
        Value::Object(o) if o.borrow().class == ClassTag::Date => {
            if let Slots::Date(ms) = o.borrow().slots {
                Ok(ms)
            } else {
                Ok(f64::NAN)
            }
        }
        _ => Err(ctx.type_error("Date method called on incompatible receiver")),
    }
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

pub fn install(ctx: &mut Context) {
    let proto = ctx.intrinsics.date_proto.clone();
    let ctor = ctx.intrinsics.date_ctor.clone();

    ctor.borrow_mut().slots = Slots::Function(FunctionData {
        name: JsString::from_str("Date"),
        length: 7,
        kind: FunctionKind::Native(Rc::new(
            |ctx: &mut Context, _this: Value, args: Vec<Value>| {
                let ms = match args.len() {
                    0 => ctx.now_ms(),
                    1 => match &args[0] {
                        Value::Number(n) => *n,
                        v => {
                            let s = crate::ops::to_string(ctx, v.clone())?.to_string_lossy();
                            parse_date_string(&s).unwrap_or(f64::NAN)
                        }
                    },
                    _ => {
                        let mut nums = Vec::new();
                        for a in &args {
                            nums.push(crate::ops::to_number(ctx, a.clone())?);
                        }
                        let y = nums.first().cloned().unwrap_or(f64::NAN);
                        let year = if y != 0.0 && y.abs() < 100.0 {
                            y + 1900.0
                        } else {
                            y
                        };
                        let p = Parts {
                            year: year as i32,
                            month: nums.get(1).cloned().unwrap_or(0.0) as i32 + 1,
                            day: nums.get(2).cloned().unwrap_or(1.0) as i32,
                            hour: nums.get(3).cloned().unwrap_or(0.0) as i32,
                            min: nums.get(4).cloned().unwrap_or(0.0) as i32,
                            sec: nums.get(5).cloned().unwrap_or(0.0) as i32,
                            ms: nums.get(6).cloned().unwrap_or(0.0) as i32,
                        };
                        if nums.iter().any(|n| n.is_nan()) {
                            f64::NAN
                        } else {
                            ms_from_parts(&p, false)
                        }
                    }
                };
                let d = Obj::ordinary(Some(ctx.intrinsics.date_proto.clone()), ClassTag::Date);
                d.borrow_mut().slots = Slots::Date(ms);
                Ok(Value::Object(d))
            },
        )),
    });
    ctor.borrow_mut().props.set(
        PropKey::from_str("prototype"),
        Prop::data(Value::Object(proto.clone()), false, false, false),
    );

    let now_fn = ctx.new_native_fn("now", 0, Rc::new(
        |ctx: &mut Context, _t: Value, _a: Vec<Value>| Ok(Value::Number(ctx.now_ms())),
    ));
    ctor.borrow_mut().props.set(
        PropKey::from_str("now"),
        Prop::data(now_fn, true, false, true),
    );

    let parse_fn = ctx.new_native_fn("parse", 1, Rc::new(
        |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let s = match args.first() {
                Some(v) => crate::ops::to_string(ctx, v.clone())?.to_string_lossy(),
                None => String::new(),
            };
            Ok(Value::Number(parse_date_string(&s).unwrap_or(f64::NAN)))
        },
    ));
    ctor.borrow_mut().props.set(
        PropKey::from_str("parse"),
        Prop::data(parse_fn, true, false, true),
    );

    let utc_fn = ctx.new_native_fn("UTC", 7, Rc::new(
        |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let mut nums = Vec::new();
            for a in &args {
                nums.push(crate::ops::to_number(ctx, a.clone())?);
            }
            let y = nums.first().cloned().unwrap_or(f64::NAN);
            let year = if y != 0.0 && y.abs() < 100.0 { y + 1900.0 } else { y };
            let p = Parts {
                year: year as i32,
                month: nums.get(1).cloned().unwrap_or(0.0) as i32 + 1,
                day: nums.get(2).cloned().unwrap_or(1.0) as i32,
                hour: nums.get(3).cloned().unwrap_or(0.0) as i32,
                min: nums.get(4).cloned().unwrap_or(0.0) as i32,
                sec: nums.get(5).cloned().unwrap_or(0.0) as i32,
                ms: nums.get(6).cloned().unwrap_or(0.0) as i32,
            };
            if nums.iter().any(|n| n.is_nan()) {
                Ok(Value::Number(f64::NAN))
            } else {
                Ok(Value::Number(ms_from_parts(&p, true)))
            }
        },
    ));
    ctor.borrow_mut().props.set(
        PropKey::from_str("UTC"),
        Prop::data(utc_fn, true, false, true),
    );

    macro_rules! dmethod {
        ($ctx:expr, $proto:expr, $name:expr, $arity:expr, $f:expr) => {{
            let f = $ctx.new_native_fn($name, $arity, Rc::new($f));
            $proto.borrow_mut().props.set(
                PropKey::from_str($name),
                Prop::data(f, true, false, true),
            );
        }};
    }

    dmethod!(ctx, proto, "getTime", 0, |ctx: &mut Context, this: Value, _a: Vec<Value>| {
        Ok(Value::Number(date_of(ctx, &this)?))
    });
    dmethod!(ctx, proto, "valueOf", 0, |ctx: &mut Context, this: Value, _a: Vec<Value>| {
        Ok(Value::Number(date_of(ctx, &this)?))
    });
    dmethod!(ctx, proto, "getTimezoneOffset", 0, |_ctx: &mut Context, _this: Value, _a: Vec<Value>| {
        Ok(Value::Number(-local_offset_minutes()))
    });

    // component getters (UTC & local variants)
    macro_rules! getter_utc {
        ($ctx:expr, $proto:expr, $name:literal, $field:ident) => {{
            dmethod!($ctx, $proto, concat!("getUTC", $name), 0, |ctx: &mut Context, this: Value, _a: Vec<Value>| {
                let ms = date_of(ctx, &this)?;
                if ms.is_nan() { return Ok(Value::Number(f64::NAN)); }
                let p = parts_from_ms(ms);
                Ok(Value::Number(p.$field as f64))
            });
            dmethod!($ctx, $proto, concat!("get", $name), 0, |ctx: &mut Context, this: Value, _a: Vec<Value>| {
                let ms = date_of(ctx, &this)?;
                if ms.is_nan() { return Ok(Value::Number(f64::NAN)); }
                let p = parts_from_ms(ms + local_offset_minutes() * 60000.0);
                Ok(Value::Number(p.$field as f64))
            });
        }};
    }

    getter_utc!(ctx, proto, "FullYear", year);
    getter_utc!(ctx, proto, "Month", month);
    getter_utc!(ctx, proto, "Date", day);
    getter_utc!(ctx, proto, "Hours", hour);
    getter_utc!(ctx, proto, "Minutes", min);
    getter_utc!(ctx, proto, "Seconds", sec);
    getter_utc!(ctx, proto, "Milliseconds", ms);

    dmethod!(ctx, proto, "getDay", 0, |ctx: &mut Context, this: Value, _a: Vec<Value>| {
        let ms = date_of(ctx, &this)?;
        if ms.is_nan() { return Ok(Value::Number(f64::NAN)); }
        let days = (ms / 86400000.0).floor() as i64;
        Ok(Value::int(((days % 7 + 7 + 4) % 7) as i64)) // 1970-01-01 was Thursday
    });
    dmethod!(ctx, proto, "getUTCDay", 0, |ctx: &mut Context, this: Value, _a: Vec<Value>| {
        let ms = date_of(ctx, &this)?;
        if ms.is_nan() { return Ok(Value::Number(f64::NAN)); }
        let days = (ms / 86400000.0).floor() as i64;
        Ok(Value::int(((days % 7 + 7 + 4) % 7) as i64))
    });

    // setters (minimal: setTime + full setters for common ops)
    dmethod!(ctx, proto, "setTime", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let o = this_date_obj(ctx, &this)?;
        let ms = crate::ops::to_number(ctx, args.first().cloned().unwrap_or(Value::Undefined))?;
        o.borrow_mut().slots = Slots::Date(ms);
        Ok(Value::Number(ms))
    });

    dmethod!(ctx, proto, "toISOString", 0, |ctx: &mut Context, this: Value, _a: Vec<Value>| {
        let ms = date_of(ctx, &this)?;
        if ms.is_nan() {
            return Err(ctx.range_error("Invalid time value"));
        }
        let p = parts_from_ms(ms);
        Ok(Value::str(&format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            p.year, p.month, p.day, p.hour, p.min, p.sec, p.ms
        )))
    });

    dmethod!(ctx, proto, "toJSON", 1, |ctx: &mut Context, this: Value, _a: Vec<Value>| {
        let ms = date_of(ctx, &this)?;
        if ms.is_nan() {
            return Ok(Value::Null);
        }
        let to_iso = crate::ops::get_prop(ctx, &this.as_object().expect("date"), &PropKey::from_str("toISOString"))?;
        let iso = ctx.call_value(to_iso, this.clone(), vec![])?;
        Ok(iso)
    });

    dmethod!(ctx, proto, "toString", 0, |ctx: &mut Context, this: Value, _a: Vec<Value>| {
        let ms = date_of(ctx, &this)?;
        if ms.is_nan() {
            return Ok(Value::str("Invalid Date"));
        }
        let p = parts_from_ms(ms + local_offset_minutes() * 60000.0);
        let days = ((ms + local_offset_minutes() * 60000.0) / 86400000.0).floor() as i64;
        let dow = ((days % 7 + 7 + 4) % 7) as usize;
        Ok(Value::str(&format!(
            "{} {} {:02} {:04} {:02}:{:02}:{:02} GMT+0000 (Coordinated Universal Time)",
            DAYS[dow], MONTHS[(p.month - 1).clamp(0, 11) as usize], p.day, p.year, p.hour, p.min, p.sec
        )))
    });

    dmethod!(ctx, proto, "toUTCString", 0, |ctx: &mut Context, this: Value, _a: Vec<Value>| {
        let ms = date_of(ctx, &this)?;
        if ms.is_nan() {
            return Ok(Value::str("Invalid Date"));
        }
        let p = parts_from_ms(ms);
        let days = (ms / 86400000.0).floor() as i64;
        let dow = ((days % 7 + 7 + 4) % 7) as usize;
        Ok(Value::str(&format!(
            "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
            DAYS[dow], p.day, MONTHS[(p.month - 1).clamp(0, 11) as usize], p.year, p.hour, p.min, p.sec
        )))
    });
    dmethod!(ctx, proto, "toGMTString", 0, |ctx: &mut Context, this: Value, _a: Vec<Value>| {
        let to_utc = crate::ops::get_prop(ctx, &this.as_object().expect("date"), &PropKey::from_str("toUTCString"))?;
        ctx.call_value(to_utc, this, vec![])
    });
    dmethod!(ctx, proto, "toLocaleString", 0, |ctx: &mut Context, this: Value, _a: Vec<Value>| {
        let to_str = crate::ops::get_prop(ctx, &this.as_object().expect("date"), &PropKey::from_str("toString"))?;
        ctx.call_value(to_str, this, vec![])
    });
    dmethod!(ctx, proto, "toLocaleDateString", 0, |ctx: &mut Context, this: Value, _a: Vec<Value>| {
        let ms = date_of(ctx, &this)?;
        if ms.is_nan() { return Ok(Value::str("Invalid Date")); }
        let p = parts_from_ms(ms + local_offset_minutes() * 60000.0);
        Ok(Value::str(&format!("{:04}-{:02}-{:02}", p.year, p.month, p.day)))
    });
    dmethod!(ctx, proto, "toLocaleTimeString", 0, |ctx: &mut Context, this: Value, _a: Vec<Value>| {
        let ms = date_of(ctx, &this)?;
        if ms.is_nan() { return Ok(Value::str("Invalid Date")); }
        let p = parts_from_ms(ms + local_offset_minutes() * 60000.0);
        Ok(Value::str(&format!("{:02}:{:02}:{:02}", p.hour, p.min, p.sec)))
    });

    // setFullYear & friends (commonly used)
    dmethod!(ctx, proto, "setFullYear", 3, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        set_component(ctx, &this, &args, 0, false, SetWhat::Year)
    });
    dmethod!(ctx, proto, "setMonth", 2, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        set_component(ctx, &this, &args, 1, false, SetWhat::Month)
    });
    dmethod!(ctx, proto, "setDate", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        set_component(ctx, &this, &args, 2, false, SetWhat::Day)
    });
    dmethod!(ctx, proto, "setHours", 4, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        set_component(ctx, &this, &args, 3, false, SetWhat::Hour)
    });
    dmethod!(ctx, proto, "setMinutes", 3, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        set_component(ctx, &this, &args, 4, false, SetWhat::Min)
    });
    dmethod!(ctx, proto, "setSeconds", 2, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        set_component(ctx, &this, &args, 5, false, SetWhat::Sec)
    });
    dmethod!(ctx, proto, "setMilliseconds", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        set_component(ctx, &this, &args, 6, false, SetWhat::Ms)
    });
}

#[derive(Clone, Copy)]
enum SetWhat {
    Year,
    Month,
    Day,
    Hour,
    Min,
    Sec,
    Ms,
}

fn this_date_obj(ctx: &mut Context, this: &Value) -> JsResult<Obj> {
    match this {
        Value::Object(o) if o.borrow().class == ClassTag::Date => Ok(o.clone()),
        _ => Err(ctx.type_error("Date method called on incompatible receiver")),
    }
}

fn set_component(
    ctx: &mut Context,
    this: &Value,
    args: &[Value],
    idx: usize,
    _utc: bool,
    what: SetWhat,
) -> JsResult<Value> {
    let o = this_date_obj(ctx, this)?;
    let cur = date_of(ctx, this)?;
    let mut p = if cur.is_nan() {
        Parts { year: 1970, month: 1, day: 1, hour: 0, min: 0, sec: 0, ms: 0 }
    } else {
        parts_from_ms(cur + local_offset_minutes() * 60000.0)
    };
    let n = match args.get(idx) {
        Some(v) if !v.is_undefined() => crate::ops::to_number(ctx, v.clone())?,
        _ => return Ok(Value::Number(f64::NAN)),
    };
    match what {
        SetWhat::Year => p.year = n as i32,
        SetWhat::Month => p.month = n as i32 + 1,
        SetWhat::Day => p.day = n as i32,
        SetWhat::Hour => p.hour = n as i32,
        SetWhat::Min => p.min = n as i32,
        SetWhat::Sec => p.sec = n as i32,
        SetWhat::Ms => p.ms = n as i32,
    }
    let ms = ms_from_parts(&p, false);
    o.borrow_mut().slots = Slots::Date(ms);
    Ok(Value::Number(ms))
}

/// ISO 8601 parser + common formats.
pub fn parse_date_string(s: &str) -> Option<f64> {
    let t = s.trim();
    // ISO: YYYY-MM-DD[THH:MM[:SS[.mmm]]][Z|±HH:MM]
    let bytes = t.as_bytes();
    if bytes.len() >= 10 && bytes[4] == b'-' && bytes[7] == b'-' {
        let year: i32 = t[0..4].parse().ok()?;
        let month: i32 = t[5..7].parse().ok()?;
        let day: i32 = t[8..10].parse().ok()?;
        let mut hour = 0;
        let mut min = 0;
        let mut sec = 0;
        let mut ms = 0;
        let mut tz_offset_min = 0.0;
        let mut has_tz = false;
        let mut rest = &t[10..];
        if rest.starts_with('T') || rest.starts_with(' ') {
            rest = &rest[1..];
            let hb: Vec<char> = rest.chars().collect();
            if hb.len() >= 5 && hb[2] == ':' {
                hour = rest[0..2].parse().ok()?;
                min = rest[3..5].parse().ok()?;
                rest = &rest[5..];
                if rest.starts_with(':') {
                    sec = rest[1..3].parse().ok()?;
                    rest = &rest[3..];
                }
                if rest.starts_with('.') {
                    let frac: String = rest[1..]
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    rest = &rest[1 + frac.len()..];
                    let mut v = frac.parse::<i32>().unwrap_or(0);
                    for _ in frac.len()..3 {
                        v *= 10;
                    }
                    ms = v;
                }
            }
            if rest == "Z" {
                has_tz = true;
            } else if (rest.starts_with('+') || rest.starts_with('-')) && rest.len() >= 6 {
                let sign = if rest.starts_with('-') { -1.0 } else { 1.0 };
                let hh: f64 = rest[1..3].parse().ok()?;
                let mm: f64 = rest[4..6].parse().ok()?;
                tz_offset_min = sign * (hh * 60.0 + mm);
                has_tz = true;
            }
        }
        let p = Parts { year, month, day, hour, min, sec, ms };
        let mut v = ms_from_parts(&p, true);
        if has_tz {
            v += tz_offset_min * 60000.0;
        }
        return Some(v);
    }
    // fallback formats: "Jan 1 2024", "2024/01/02", RFC-ish
    let toks: Vec<&str> = t.split_whitespace().collect();
    if toks.len() >= 3 {
        let month_idx = MONTHS.iter().position(|m| toks[0].starts_with(m));
        let (month, day, year) = if let Some(mi) = month_idx {
            (mi as i32 + 1, toks[1].trim_end_matches(',').parse::<i32>().ok()?, toks[2].parse::<i32>().ok()?)
        } else {
            let parts: Vec<i32> = toks[0]
                .split(['/', '-'])
                .filter_map(|p| p.parse().ok())
                .collect();
            if parts.len() == 3 {
                (parts[1], parts[2], if parts[0] < 100 { parts[0] + 2000 } else { parts[0] })
            } else {
                return None;
            }
        };
        let mut p = Parts { year, month, day, hour: 0, min: 0, sec: 0, ms: 0 };
        // time part
        for tok in &toks {
            if tok.contains(':') {
                let tp: Vec<i32> = tok.split(':').filter_map(|x| x.parse().ok()).collect();
                if tp.len() >= 2 {
                    p.hour = tp[0];
                    p.min = tp[1];
                    if tp.len() >= 3 {
                        p.sec = tp[2];
                    }
                }
            }
        }
        return Some(ms_from_parts(&p, false));
    }
    None
}
