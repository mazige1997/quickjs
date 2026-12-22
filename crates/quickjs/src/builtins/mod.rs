//! Standard library setup (mirrors quickjs's js_std_... / libbf registration
//! and the js_xxx.c builtin modules).

pub mod number;
pub mod promise;
pub mod regexp;
pub mod array;
pub mod string;
pub mod object;
pub mod function;
pub mod json;
pub mod math;
pub mod map_set;
pub mod generator;
pub mod date;
pub mod console;
pub mod reflect;
pub mod typed_array;

use crate::interp::{Env, RunResult};
use crate::realm::{Context, Intrinsics, WellKnown};
use crate::value::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

pub fn init_context() -> Context {
    // ---- prototypes ----
    let object_proto = Obj::ordinary(None, ClassTag::Object);
    let function_proto = Obj::ordinary(Some(object_proto.clone()), ClassTag::Function);
    function_proto.borrow_mut().slots = Slots::Function(FunctionData {
        name: JsString::from_str(""),
        length: 0,
        kind: FunctionKind::Native(Rc::new(|_ctx, _this, _args| Ok(Value::Undefined))),
    });
    let array_proto = Obj::ordinary(Some(object_proto.clone()), ClassTag::Array);
    array_proto.borrow_mut().slots = Slots::ArrayElements(RefCell::new(Vec::new()));
    array_proto.borrow_mut().props.set(
        PropKey::from_str("length"),
        Prop::data(Value::int(0), true, false, false),
    );
    let string_proto = Obj::ordinary(Some(object_proto.clone()), ClassTag::String);
    let number_proto = Obj::ordinary(Some(object_proto.clone()), ClassTag::Number);
    let boolean_proto = Obj::ordinary(Some(object_proto.clone()), ClassTag::Boolean);
    let symbol_proto = Obj::ordinary(Some(object_proto.clone()), ClassTag::Symbol);
    let error_proto = Obj::ordinary(Some(object_proto.clone()), ClassTag::Error);
    let map_proto = Obj::ordinary(Some(object_proto.clone()), ClassTag::Map);
    let set_proto = Obj::ordinary(Some(object_proto.clone()), ClassTag::Set);
    let weakmap_proto = Obj::ordinary(Some(object_proto.clone()), ClassTag::WeakMap);
    let weakset_proto = Obj::ordinary(Some(object_proto.clone()), ClassTag::WeakSet);
    let regexp_proto = Obj::ordinary(Some(object_proto.clone()), ClassTag::RegExp);
    let date_proto = Obj::ordinary(Some(object_proto.clone()), ClassTag::Date);
    let promise_proto = Obj::ordinary(Some(object_proto.clone()), ClassTag::Promise);
    let iter_proto = Obj::ordinary(Some(object_proto.clone()), ClassTag::Object);
    let generator_proto = Obj::ordinary(Some(iter_proto.clone()), ClassTag::Generator);
    let string_iter_proto = Obj::ordinary(Some(iter_proto.clone()), ClassTag::Object);
    let array_iter_proto = Obj::ordinary(Some(iter_proto.clone()), ClassTag::Object);
    let map_iter_proto = Obj::ordinary(Some(iter_proto.clone()), ClassTag::Object);
    let set_iter_proto = Obj::ordinary(Some(iter_proto.clone()), ClassTag::Object);

    let math_obj = Obj::ordinary(Some(object_proto.clone()), ClassTag::Object);
    let json_obj = Obj::ordinary(Some(object_proto.clone()), ClassTag::Object);
    let reflect_obj = Obj::ordinary(Some(object_proto.clone()), ClassTag::Object);
    let console_obj = Obj::ordinary(Some(object_proto.clone()), ClassTag::Object);

    // constructors
    let object_ctor = Obj::ordinary(Some(function_proto.clone()), ClassTag::Function);
    let function_ctor = Obj::ordinary(Some(function_proto.clone()), ClassTag::Function);
    let array_ctor = Obj::ordinary(Some(function_proto.clone()), ClassTag::Function);
    let string_ctor = Obj::ordinary(Some(function_proto.clone()), ClassTag::Function);
    let number_ctor = Obj::ordinary(Some(function_proto.clone()), ClassTag::Function);
    let boolean_ctor = Obj::ordinary(Some(function_proto.clone()), ClassTag::Function);
    let symbol_ctor = Obj::ordinary(Some(function_proto.clone()), ClassTag::Function);
    let map_ctor = Obj::ordinary(Some(function_proto.clone()), ClassTag::Function);
    let set_ctor = Obj::ordinary(Some(function_proto.clone()), ClassTag::Function);
    let weakmap_ctor = Obj::ordinary(Some(function_proto.clone()), ClassTag::Function);
    let weakset_ctor = Obj::ordinary(Some(function_proto.clone()), ClassTag::Function);
    let regexp_ctor = Obj::ordinary(Some(function_proto.clone()), ClassTag::Function);
    let date_ctor = Obj::ordinary(Some(function_proto.clone()), ClassTag::Function);
    let promise_ctor = Obj::ordinary(Some(function_proto.clone()), ClassTag::Function);
    let error_ctor = Obj::ordinary(Some(function_proto.clone()), ClassTag::Function);

    object_proto.borrow_mut().props.set(
        PropKey::from_str("constructor"),
        Prop::data(Value::Object(object_ctor.clone()), true, false, true),
    );
    function_proto.borrow_mut().props.set(
        PropKey::from_str("constructor"),
        Prop::data(Value::Object(function_ctor.clone()), true, false, true),
    );
    array_proto.borrow_mut().props.set(
        PropKey::from_str("constructor"),
        Prop::data(Value::Object(array_ctor.clone()), true, false, true),
    );

    let intrinsics = Intrinsics {
        object_proto: object_proto.clone(),
        function_proto: function_proto.clone(),
        array_proto: array_proto.clone(),
        string_proto: string_proto.clone(),
        number_proto: number_proto.clone(),
        boolean_proto: boolean_proto.clone(),
        symbol_proto: symbol_proto.clone(),
        error_proto: error_proto.clone(),
        error_ctor: error_ctor.clone(),
        error_ctors: HashMap::new(),
        map_proto,
        set_proto,
        weakmap_proto,
        weakset_proto,
        regexp_proto: regexp_proto.clone(),
        date_proto,
        promise_proto: promise_proto.clone(),
        generator_proto: generator_proto.clone(),
        iter_proto: iter_proto.clone(),
        string_iter_proto,
        array_iter_proto,
        map_iter_proto,
        set_iter_proto,
        math_obj,
        json_obj,
        reflect_obj,
        console_obj,
        object_ctor: object_ctor.clone(),
        function_ctor,
        array_ctor: array_ctor.clone(),
        string_ctor: string_ctor.clone(),
        number_ctor: number_ctor.clone(),
        boolean_ctor,
        symbol_ctor: symbol_ctor.clone(),
        map_ctor,
        set_ctor,
        weakmap_ctor,
        weakset_ctor,
        regexp_ctor: regexp_ctor.clone(),
        date_ctor,
        promise_ctor,
    };

    // well-known symbols
    let mut wk_make = |name: &str| {
        Sym(Rc::new(SymbolData {
            id: 0, // replaced below via counter
            description: Some(JsString::from_str(name)),
        }))
    };
    let well_known = WellKnown {
        async_iterator: wk_make("Symbol.asyncIterator"),
        has_instance: wk_make("Symbol.hasInstance"),
        iterator: wk_make("Symbol.iterator"),
        match_: wk_make("Symbol.match"),
        replace: wk_make("Symbol.replace"),
        search: wk_make("Symbol.search"),
        split: wk_make("Symbol.split"),
        species: wk_make("Symbol.species"),
        to_primitive: wk_make("Symbol.toPrimitive"),
        to_string_tag: wk_make("Symbol.toStringTag"),
        is_concat_spreadable: wk_make("Symbol.isConcatSpreadable"),
    };

    let global = Obj::ordinary(Some(object_proto.clone()), ClassTag::Object);

    let mut ctx = Context {
        global,
        intrinsics,
        well_known,
        jobs: Default::default(),
        timers: Vec::new(),
        timer_seq: 0,
        modules: HashMap::new(),
        module_loader: None,
        strict: false,
        symbol_counter: 1000,
        symbol_registry: HashMap::new(),
        call_depth: 0,
        pending_tasks: Vec::new(),
        clock: Box::new(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as f64)
                .unwrap_or(0.0)
        }),
    };

    // assign ids to well-known symbols
    let wk = &mut ctx.well_known;
    for sym in [
        &mut wk.async_iterator,
        &mut wk.has_instance,
        &mut wk.iterator,
        &mut wk.match_,
        &mut wk.replace,
        &mut wk.search,
        &mut wk.split,
        &mut wk.species,
        &mut wk.to_primitive,
        &mut wk.to_string_tag,
        &mut wk.is_concat_spreadable,
    ] {
        ctx.symbol_counter += 1;
        let s = Sym(Rc::new(SymbolData {
            id: ctx.symbol_counter,
            description: sym.0.description.clone(),
        }));
        *sym = s;
    }

    register_core(&mut ctx, object_proto, function_proto, error_proto);

    ctx
}

/// Install methods on the core prototypes and the global object.
fn register_core(
    ctx: &mut Context,
    object_proto: Obj,
    function_proto: Obj,
    error_proto: Obj,
) {
    object::install(ctx, &object_proto);
    function::install(ctx, &function_proto);
    array::install(ctx);
    string::install(ctx);
    number::install_number(ctx);
    math::install(ctx);
    json::install(ctx);
    map_set::install(ctx);
    regexp::install(ctx);
    date::install(ctx);
    promise::install(ctx);
    generator::install(ctx);
    reflect::install(ctx);
    console::install(ctx);
    install_error(ctx, &error_proto);
    install_global(ctx);
    attach_intrinsics(ctx);
}

/// Attach builtin constructors & objects to the global object.
fn attach_intrinsics(ctx: &mut Context) {
    let g = ctx.global.clone();
    let props: Vec<(&str, Value)> = vec![
        ("console", Value::Object(ctx.intrinsics.console_obj.clone())),
        ("Math", Value::Object(ctx.intrinsics.math_obj.clone())),
        ("JSON", Value::Object(ctx.intrinsics.json_obj.clone())),
        ("Reflect", Value::Object(ctx.intrinsics.reflect_obj.clone())),
        ("Object", Value::Object(ctx.intrinsics.object_ctor.clone())),
        ("Function", Value::Object(ctx.intrinsics.function_ctor.clone())),
        ("Array", Value::Object(ctx.intrinsics.array_ctor.clone())),
        ("String", Value::Object(ctx.intrinsics.string_ctor.clone())),
        ("Number", Value::Object(ctx.intrinsics.number_ctor.clone())),
        ("Boolean", Value::Object(ctx.intrinsics.boolean_ctor.clone())),
        ("Symbol", Value::Object(ctx.intrinsics.symbol_ctor.clone())),
        ("Map", Value::Object(ctx.intrinsics.map_ctor.clone())),
        ("Set", Value::Object(ctx.intrinsics.set_ctor.clone())),
        ("WeakMap", Value::Object(ctx.intrinsics.weakmap_ctor.clone())),
        ("WeakSet", Value::Object(ctx.intrinsics.weakset_ctor.clone())),
        ("RegExp", Value::Object(ctx.intrinsics.regexp_ctor.clone())),
        ("Date", Value::Object(ctx.intrinsics.date_ctor.clone())),
        ("Promise", Value::Object(ctx.intrinsics.promise_ctor.clone())),
    ];
    for (name, v) in props {
        g.borrow_mut().props.set(
            PropKey::from_str(name),
            Prop::data(v, true, false, true),
        );
    }
}

// ---------------------------------------------------------------------------
// Error constructors
// ---------------------------------------------------------------------------

const ERROR_KINDS: [&str; 7] = [
    "Error",
    "TypeError",
    "RangeError",
    "ReferenceError",
    "SyntaxError",
    "EvalError",
    "URIError",
];

fn install_error(ctx: &mut Context, error_proto: &Obj) {
    let mut prev_proto = error_proto.clone();
    for (i, kind) in ERROR_KINDS.iter().enumerate() {
        let proto = if i == 0 {
            error_proto.clone()
        } else {
            let p = Obj::ordinary(Some(prev_proto.clone()), ClassTag::Error);
            p.borrow_mut().props.set(
                PropKey::from_str("name"),
                Prop::data(Value::str(kind), true, false, true),
            );
            p.borrow_mut().props.set(
                PropKey::from_str("message"),
                Prop::data(Value::str(""), true, false, true),
            );
            prev_proto = p.clone();
            p
        };
        if i == 0 {
            error_proto.borrow_mut().props.set(
                PropKey::from_str("name"),
                Prop::data(Value::str("Error"), true, false, true),
            );
            error_proto.borrow_mut().props.set(
                PropKey::from_str("message"),
                Prop::data(Value::str(""), true, false, true),
            );
        }
        let kind_s = kind.to_string();
        let proto_for_ctor = proto.clone();
        let ctor = ctx.new_native_fn(kind, 1, Rc::new(
            move |ctx: &mut Context, _this: Value, args: Vec<Value>| {
                let msg = match args.first() {
                    Some(v) if !v.is_undefined() => crate::ops::to_string(ctx, v.clone())?
                        .to_string_lossy(),
                    _ => String::new(),
                };
                let err = crate::ops::create_error(ctx, &kind_s, &msg);
                Ok(err)
            },
        ));
        let w = ctor;
        let ctor_obj = w.as_object().expect("error ctor");
        ctor_obj.borrow_mut().props.set(
            PropKey::from_str("prototype"),
            Prop::data(Value::Object(proto.clone()), false, false, false),
        );
        ctx.global.borrow_mut().props.set(
            PropKey::from_str(kind),
            Prop::data(w.clone(), true, false, true),
        );
        ctx.intrinsics.error_ctors.insert(kind, ctor_obj);
        if i == 0 {
            ctx.intrinsics.error_proto = proto;
        }
    }
}

// ---------------------------------------------------------------------------
// Global functions
// ---------------------------------------------------------------------------

fn install_global(ctx: &mut Context) {
    let g = ctx.global.clone();

    // globalThis self-reference
    g.borrow_mut().props.set(
        PropKey::from_str("globalThis"),
        Prop::data(Value::Object(g.clone()), true, false, true),
    );
    g.borrow_mut().props.set(
        PropKey::from_str("undefined"),
        Prop::data(Value::Undefined, false, false, false),
    );
    g.borrow_mut().props.set(
        PropKey::from_str("NaN"),
        Prop::data(Value::Number(f64::NAN), false, false, false),
    );
    g.borrow_mut().props.set(
        PropKey::from_str("Infinity"),
        Prop::data(Value::Number(f64::INFINITY), false, false, false),
    );

    let global_for_eval = g.clone();
    let eval_fn = ctx.new_native_fn("eval", 1, Rc::new(
        move |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let src = match args.first() {
                Some(Value::String(s)) => s.to_string_lossy(),
                Some(v) => crate::ops::to_string(ctx, v.clone())?.to_string_lossy(),
                None => String::new(),
            };
            let prev_strict = ctx.strict;
            ctx.strict = false;
            let r = ctx.eval_with_options(&src, false);
            ctx.strict = prev_strict;
            r
        },
    ));
    let _ = global_for_eval;
    define_global_fn(ctx, g.clone(), "eval", eval_fn);

    let parse_int = ctx.new_native_fn("parseInt", 2, Rc::new(
        |_ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let s = match args.first() {
                Some(v) => primitive_to_string(v).to_string_lossy(),
                None => String::new(),
            };
            let radix = match args.get(1) {
                Some(Value::Number(n)) => *n as i32,
                _ => 0,
            };
            Ok(Value::Number(parse_int_impl(&s, radix)))
        },
    ));
    define_global_fn(ctx, g.clone(), "parseInt", parse_int);

    let parse_float = ctx.new_native_fn("parseFloat", 1, Rc::new(
        |_ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let s = match args.first() {
                Some(v) => primitive_to_string(v).to_string_lossy(),
                None => String::new(),
            };
            Ok(Value::Number(parse_float_impl(&s)))
        },
    ));
    define_global_fn(ctx, g.clone(), "parseFloat", parse_float);

    let is_nan = ctx.new_native_fn("isNaN", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let n = match args.first() {
                Some(v) => crate::ops::to_number(ctx, v.clone())?,
                None => f64::NAN,
            };
            Ok(Value::Bool(n.is_nan()))
        },
    ));
    define_global_fn(ctx, g.clone(), "isNaN", is_nan);

    let is_finite = ctx.new_native_fn("isFinite", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let n = match args.first() {
                Some(v) => crate::ops::to_number(ctx, v.clone())?,
                None => f64::NAN,
            };
            Ok(Value::Bool(n.is_finite()))
        },
    ));
    define_global_fn(ctx, g.clone(), "isFinite", is_finite);

    for (name, arity, encode) in [
        ("decodeURI", 1, false),
        ("decodeURIComponent", 1, false),
        ("encodeURI", 1, true),
        ("encodeURIComponent", 1, true),
    ] {
        let is_component = name.contains("Component");
        let encoding = encode;
        let f = ctx.new_native_fn(name, arity, Rc::new(
            move |ctx: &mut Context, _this: Value, args: Vec<Value>| {
                let s = match args.first() {
                    Some(v) => crate::ops::to_string(ctx, v.clone())?.to_string_lossy(),
                    None => String::new(),
                };
                match uri_transform(&s, encoding, is_component) {
                    Ok(r) => Ok(Value::str(&r)),
                    Err(e) => Err(ctx.throw_error_of("URIError", &e)),
                }
            },
        ));
        define_global_fn(ctx, g.clone(), name, f);
    }

    // setTimeout / clearTimeout / setInterval emulation via the timer queue
    let set_timeout = ctx.new_native_fn("setTimeout", 2, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let f = args.first().cloned().unwrap_or(Value::Undefined);
            let delay = match args.get(1) {
                Some(v) => crate::ops::to_number(ctx, v.clone()).unwrap_or(0.0),
                None => 0.0,
            };
            let rest: Vec<Value> = args.iter().skip(2).cloned().collect();
            let id = ctx.set_timeout(f, rest, delay);
            Ok(Value::int(id as i64))
        },
    ));
    define_global_fn(ctx, g.clone(), "setTimeout", set_timeout.clone());

    let clear_timeout = ctx.new_native_fn("clearTimeout", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            if let Some(v) = args.first() {
                let id = crate::ops::to_number(ctx, v.clone()).unwrap_or(0.0) as u64;
                ctx.clear_timeout(id);
            }
            Ok(Value::Undefined)
        },
    ));
    define_global_fn(ctx, g.clone(), "clearTimeout", clear_timeout.clone());
    define_global_fn(ctx, g.clone(), "setInterval", set_timeout.clone());
    define_global_fn(ctx, g.clone(), "clearInterval", clear_timeout);

    // queueMicrotask
    let qm = ctx.new_native_fn("queueMicrotask", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let f = args.first().cloned().unwrap_or(Value::Undefined);
            ctx.enqueue_job(Box::new(move |ctx: &mut Context| {
                let _ = ctx.call_value(f, Value::Undefined, vec![]);
            }));
            Ok(Value::Undefined)
        },
    ));
    define_global_fn(ctx, g.clone(), "queueMicrotask", qm);

    // atob / btoa (base64 with latin1 semantics)
    let b64chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let b64chars_owned = b64chars.to_string();
    let btoa_fn = ctx.new_native_fn("btoa", 1, Rc::new(
        move |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let s = match args.first() {
                Some(v) => crate::ops::to_string(ctx, v.clone())?.to_string_lossy(),
                None => String::new(),
            };
            let chars = &b64chars_owned;
            for c in s.chars() {
                if (c as u32) > 0xFF {
                    return Err(ctx.throw_error_of("InvalidCharacterError", "btoa: string contains characters outside of the Latin1 range"));
                }
            }
            let bytes: Vec<u8> = s.chars().map(|c| c as u8).collect();
            let mut out = String::new();
            for chunk in bytes.chunks(3) {
                let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
                out.push(chars.as_bytes()[(b[0] >> 2) as usize] as char);
                out.push(chars.as_bytes()[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
                out.push(if chunk.len() > 1 { chars.as_bytes()[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char } else { '=' });
                out.push(if chunk.len() > 2 { chars.as_bytes()[(b[2] & 63) as usize] as char } else { '=' });
            }
            Ok(Value::str(&out))
        },
    ));
    define_global_fn(ctx, g.clone(), "btoa", btoa_fn);

    let atob_fn = ctx.new_native_fn("atob", 1, Rc::new(
        |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let s = match args.first() {
                Some(v) => crate::ops::to_string(ctx, v.clone())?.to_string_lossy(),
                None => String::new(),
            };
            let cleaned: String = s.chars().filter(|c| !crate::builtins::number::js_trim_char(*c)).collect();
            if cleaned.len() % 4 != 0 {
                return Err(ctx.throw_error_of("InvalidCharacterError", "atob: invalid base64 length"));
            }
            let table = |c: u8| -> Option<u32> {
                let ch = c as char;
                match ch {
                    'A'..='Z' => Some(ch as u32 - 'A' as u32),
                    'a'..='z' => Some(ch as u32 - 'a' as u32 + 26),
                    '0'..='9' => Some(ch as u32 - '0' as u32 + 52),
                    '+' => Some(62),
                    '/' => Some(63),
                    _ => None,
                }
            };
            let bytes = cleaned.as_bytes();
            let mut out: Vec<u8> = Vec::new();
            for chunk in bytes.chunks(4) {
                let mut vals = [0u32; 4];
                let mut pads = 0usize;
                for (i, &c) in chunk.iter().enumerate() {
                    if c == b'=' {
                        pads += 1;
                        vals[i] = 0;
                    } else {
                        match table(c) {
                            Some(v) => vals[i] = v,
                            None => return Err(ctx.throw_error_of("InvalidCharacterError", "atob: invalid character")),
                        }
                    }
                }
                let n = (vals[0] << 18) | (vals[1] << 12) | (vals[2] << 6) | vals[3];
                out.push((n >> 16) as u8);
                if pads < 2 { out.push((n >> 8) as u8); }
                if pads < 1 { out.push(n as u8); }
                if pads > 2 {
                    return Err(ctx.throw_error_of("InvalidCharacterError", "atob: too many padding chars"));
                }
            }
            let out_str: String = out.iter().map(|&b| b as char).collect();
            Ok(Value::str(&out_str))
        },
    ));
    define_global_fn(ctx, g.clone(), "atob", atob_fn);

    // Uint8Array（轻量实现：底层普通数组 + set/subarray，供 protobuf/AES 爬虫脚本使用）
    typed_array::install(ctx, g.clone());

    // structuredClone-lite: deep clone via JSON round trip is lossy; do naive copy
    let sc = ctx.new_native_fn("structuredClone", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            match args.first() {
                Some(v) => deep_clone(ctx, v.clone()),
                None => Ok(Value::Undefined),
            }
        },
    ));
    define_global_fn(ctx, g.clone(), "structuredClone", sc);
}

fn define_global_fn(_ctx: &mut Context, g: Obj, name: &str, f: Value) {
    g.borrow_mut().props.set(
        PropKey::from_str(name),
        Prop::data(f, true, false, true),
    );
}

fn primitive_to_string(v: &Value) -> JsString {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => JsString::from_str(&crate::builtins::number::number_to_string(*n)),
        Value::Bool(b) => JsString::from_str(if *b { "true" } else { "false" }),
        _ => JsString::from_str(""),
    }
}

fn parse_int_impl(s: &str, radix: i32) -> f64 {
    let t = s.trim_start_matches(|c: char| crate::builtins::number::js_trim_char(c));
    let (sign, body) = if t.starts_with('-') {
        (-1.0, &t[1..])
    } else if t.starts_with('+') {
        (1.0, &t[1..])
    } else {
        (1.0, t)
    };
    let (radix, body) = if radix == 0 || radix == 16 {
        if let Some(rest) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
            (16, rest)
        } else if radix == 0 {
            (10, body)
        } else {
            (radix, body)
        }
    } else {
        (radix, body)
    };
    if !(2..=36).contains(&radix) {
        return f64::NAN;
    }
    let mut v: f64 = 0.0;
    let mut any = false;
    for c in body.chars() {
        match c.to_digit(36) {
            Some(d) if (d as i32) < radix => {
                v = v * radix as f64 + d as f64;
                any = true;
            }
            _ => break,
        }
    }
    if any {
        sign * v
    } else {
        f64::NAN
    }
}

fn parse_float_impl(s: &str) -> f64 {
    let t = s.trim_start_matches(|c: char| crate::builtins::number::js_trim_char(c));
    // find the longest valid prefix
    let bytes: Vec<char> = t.chars().collect();
    let mut end = 0usize;
    let mut seen_digit = false;
    let mut seen_dot = false;
    let mut seen_exp = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_digit() {
            seen_digit = true;
            end = i + 1;
        } else if c == '.' && !seen_dot && !seen_exp {
            seen_dot = true;
            if seen_digit {
                end = i + 1;
            }
        } else if (c == 'e' || c == 'E') && seen_digit && !seen_exp {
            // lookahead sign+digits
            let mut j = i + 1;
            if j < bytes.len() && (bytes[j] == '+' || bytes[j] == '-') {
                j += 1;
            }
            if j < bytes.len() && bytes[j].is_ascii_digit() {
                seen_exp = true;
                i = j;
                continue;
            } else {
                break;
            }
        } else if (c == '+' || c == '-') && (i == 0 || bytes[i - 1] == 'e' || bytes[i - 1] == 'E') && !seen_exp {
            if i == 0 {
                end = i + 1;
            }
        } else if c == 'I' && t[i..].starts_with("Infinity") {
            return if t.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY };
        } else {
            break;
        }
        i += 1;
    }
    if !seen_digit {
        return f64::NAN;
    }
    let prefix: String = bytes[..end].iter().collect();
    prefix.parse::<f64>().unwrap_or(f64::NAN)
}

fn uri_transform(s: &str, encode: bool, component: bool) -> Result<String, String> {
    let unreserved = |c: char| -> bool {
        c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')')
    };
    let uri_reserved = |c: char| -> bool {
        matches!(c, ';' | '/' | '?' | ':' | '@' | '&' | '=' | '+' | '$' | ',' | '#' | '[' | ']')
    };
    let mut out = String::new();
    if encode {
        let extra = if component { |c: char| false } else { uri_reserved };
        for b in s.bytes() {
            let c = b as char;
            if unreserved(c) || extra(c) {
                out.push(c);
            } else {
                out.push_str(&format!("%{:02X}", b));
            }
        }
        Ok(out)
    } else {
        let bytes = s.as_bytes();
        let mut i = 0;
        let mut buf: Vec<u8> = Vec::new();
        let allowed = |c: char| -> bool {
            if component {
                unreserved(c)
            } else {
                unreserved(c) || uri_reserved(c)
            }
        };
        while i < bytes.len() {
            if bytes[i] == b'%' {
                if i + 2 >= bytes.len()
                    || !bytes[i + 1].is_ascii_hexdigit()
                    || !bytes[i + 2].is_ascii_hexdigit()
                {
                    return Err("URI malformed".to_string());
                }
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
                buf.push(u8::from_str_radix(hex, 16).unwrap());
                i += 3;
            } else {
                buf.push(bytes[i]);
                i += 1;
            }
        }
        let decoded = String::from_utf8(buf).map_err(|_| "URI malformed".to_string())?;
        // re-encode disallowed raw characters
        let mut out2 = String::new();
        for c in decoded.chars() {
            if allowed(c) || (c as u32) > 0x7F {
                out2.push(c);
            } else {
                let mut tmp = [0u8; 4];
                for b in c.encode_utf8(&mut tmp).as_bytes() {
                    out2.push_str(&format!("%{:02X}", b));
                }
            }
        }
        out = out2;
        Ok(out)
    }
}

fn deep_clone(ctx: &mut Context, v: Value) -> Result<Value, Value> {
    fn clone(ctx: &mut Context, v: Value, seen: &mut Vec<usize>) -> Result<Value, Value> {
        Ok(match v {
            Value::Object(o) => {
                let ptr = Rc::as_ptr(&o.0) as usize;
                if seen.contains(&ptr) {
                    return Err(ctx.type_error("structuredClone cannot clone cyclic structures"));
                }
                seen.push(ptr);
                let entries: Vec<(PropKey, Prop)> = o
                    .borrow()
                    .props
                    .iter()
                    .map(|(k, p)| (k.clone(), p.clone()))
                    .collect();
                let cloned = Obj::ordinary(
                    o.borrow().prototype.clone(),
                    o.borrow().class,
                );
                for (k, p) in entries {
                    if p.is_accessor() {
                        cloned.borrow_mut().props.set(k, p);
                        continue;
                    }
                    let nv = clone(ctx, p.value, seen)?;
                    cloned
                        .borrow_mut()
                        .props
                        .set(k, Prop::data(nv, p.writable, p.enumerable, p.configurable));
                }
                seen.pop();
                Value::Object(cloned)
            }
            other => other,
        })
    }
    let mut seen = Vec::new();
    clone(ctx, v, &mut seen)
}
