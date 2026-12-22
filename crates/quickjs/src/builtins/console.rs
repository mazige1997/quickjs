//! console builtin + Reflect builtin.

use crate::error::JsResult;
use crate::realm::Context;
use crate::value::*;
use std::rc::Rc;

pub fn install(ctx: &mut Context) {
    let console = ctx.intrinsics.console_obj.clone();
    console.borrow_mut().prototype = Some(ctx.intrinsics.object_proto.clone());

    for name in ["log", "info", "warn", "error", "debug", "trace", "dir"] {
        let is_warn = name == "error" || name == "warn";
        let f = ctx.new_native_fn(name, 0, Rc::new(
            move |ctx: &mut Context, _t: Value, args: Vec<Value>| {
                let mut parts = Vec::new();
                for a in &args {
                    parts.push(format_value(ctx, a.clone(), false)?);
                }
                let tag = if is_warn { "[warn]" } else { "[log]" };
                println!("{} {}", tag, parts.join(" "));
                Ok(Value::Undefined)
            },
        ));
        console.borrow_mut().props.set(
            PropKey::from_str(name),
            Prop::data(f, true, false, true),
        );
    }
}

/// Format a value for console output (console.log semantics).
pub fn format_value(ctx: &mut Context, v: Value, top: bool) -> JsResult<String> {
    let mut seen = Vec::new();
    format_value_inner(ctx, v, top, 0, &mut seen)
}

fn format_value_inner(
    ctx: &mut Context,
    v: Value,
    top: bool,
    depth: usize,
    seen: &mut Vec<usize>,
) -> JsResult<String> {
    let _ = top;
    if depth > 8 {
        return Ok("…".to_string());
    }
    if let Value::Object(o) = &v {
        if matches!(o.borrow().class, ClassTag::Object | ClassTag::Array) {
            let ptr = Rc::as_ptr(&o.0) as usize;
            if seen.contains(&ptr) {
                return Ok("[Circular *1]".to_string());
            }
            seen.push(ptr);
            let r = format_value_dispatch(ctx, v, top, depth, seen);
            seen.pop();
            return r;
        }
    }
    format_value_dispatch(ctx, v, top, depth, seen)
}

fn format_value_dispatch(
    ctx: &mut Context,
    v: Value,
    top: bool,
    depth: usize,
    seen: &mut Vec<usize>,
) -> JsResult<String> {
    Ok(match v {
        Value::Undefined => "undefined".to_string(),
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => crate::builtins::number::number_to_string(n),
        Value::String(s) => s.to_string_lossy(),
        Value::Symbol(s) => {
            let d = match &s.0.description {
                Some(d) => d.to_string_lossy(),
                None => String::new(),
            };
            format!("Symbol({})", d)
        }
        Value::Object(o) => {
            let class = o.borrow().class;
            match class {
                ClassTag::Function => {
                    let name = o
                        .borrow()
                        .props
                        .get(&PropKey::from_str("name"))
                        .map(|p| p.value.clone())
                        .unwrap_or(Value::Undefined);
                    let name_s = crate::ops::to_string(ctx, name)?
                        .to_string_lossy();
                    if name_s.is_empty() {
                        "[Function (anonymous)]".to_string()
                    } else {
                        format!("[Function: {}]", name_s)
                    }
                }
                ClassTag::Array => {
                    let items = crate::builtins::array::dense_elements(ctx, &o);
                    let mut parts = Vec::new();
                    for item in items {
                        parts.push(format_value_inner(ctx, item, false, depth + 1, seen)?);
                    }
                    format!("[ {} ]", parts.join(", "))
                }
                ClassTag::Error => {
                    let name = crate::ops::get_prop(ctx, &o, &PropKey::from_str("name"))
                        .unwrap_or(Value::str("Error"));
                    let msg = crate::ops::get_prop(ctx, &o, &PropKey::from_str("message"))
                        .unwrap_or(Value::str(""));
                    let name_s = crate::ops::to_string(ctx, name)?.to_string_lossy();
                    let msg_s = crate::ops::to_string(ctx, msg)?.to_string_lossy();
                    if msg_s.is_empty() {
                        name_s
                    } else {
                        format!("{}: {}", name_s, msg_s)
                    }
                }
                ClassTag::Date => {
                    let tostr = crate::ops::get_prop(ctx, &o, &PropKey::from_str("toString"))?;
                    let r = ctx.call_value(tostr, Value::Object(o.clone()), vec![])?;
                    crate::ops::to_string(ctx, r)?.to_string_lossy()
                }
                ClassTag::Map => {
                    let entries = crate::builtins::map_set::map_entries_pub(ctx, &o);
                    let mut parts = Vec::new();
                    for (k, v) in entries {
                        let ks = format_value_inner(ctx, k, false, depth + 1, seen)?;
                        let vs = format_value_inner(ctx, v, false, depth + 1, seen)?;
                        parts.push(format!("{} => {}", ks, vs));
                    }
                    format!("Map({}) {{ {} }}", parts.len(), parts.join(", "))
                }
                ClassTag::Set => {
                    let items = crate::builtins::map_set::set_items_pub(ctx, &o);
                    let mut parts = Vec::new();
                    for item in items {
                        parts.push(format_value_inner(ctx, item, false, depth + 1, seen)?);
                    }
                    format!("Set({}) {{ {} }}", parts.len(), parts.join(", "))
                }
                _ => {
                    // plain object
                    let mut parts = Vec::new();
                    let keys = crate::ops::own_enumerable_string_keys(ctx, &o)?;
                    for k in keys {
                        let val = crate::ops::get_prop(ctx, &o, &k)?;
                        let vs = format_value_inner(ctx, val, false, depth + 1, seen)?;
                        parts.push(format!("{}: {}", k.to_js_string().to_string_lossy(), vs));
                    }
                    format!("{{ {} }}", parts.join(", "))
                }
            }
        }
    })
}

pub mod reflect {
    use super::*;

    pub fn install(ctx: &mut Context) {
        let r = ctx.intrinsics.reflect_obj.clone();
        r.borrow_mut().prototype = Some(ctx.intrinsics.object_proto.clone());

        macro_rules! rmethod {
            ($ctx:expr, $obj:expr, $name:expr, $arity:expr, $f:expr) => {{
                let f = $ctx.new_native_fn($name, $arity, Rc::new($f));
                $obj.borrow_mut().props.set(
                    PropKey::from_str($name),
                    Prop::data(f, true, false, true),
                );
            }};
        }

        rmethod!(ctx, r, "get", 2, |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let target = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                _ => return Err(ctx.type_error("Reflect.get called on non-object")),
            };
            let key = crate::ops::to_property_key(ctx, args.get(1).cloned().unwrap_or(Value::Undefined))?;
            crate::ops::get_prop(ctx, &target, &key)
        });

        rmethod!(ctx, r, "has", 2, |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let target = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                _ => return Err(ctx.type_error("Reflect.has called on non-object")),
            };
            let key = crate::ops::to_property_key(ctx, args.get(1).cloned().unwrap_or(Value::Undefined))?;
            crate::ops::has_prop(ctx, &target, &key).map(Value::Bool)
        });

        rmethod!(ctx, r, "set", 3, |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let target = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                _ => return Err(ctx.type_error("Reflect.set called on non-object")),
            };
            let key = crate::ops::to_property_key(ctx, args.get(1).cloned().unwrap_or(Value::Undefined))?;
            let value = args.get(2).cloned().unwrap_or(Value::Undefined);
            crate::ops::set_value(ctx, Value::Object(target), key, value).map(|_| Value::Bool(true))
        });

        rmethod!(ctx, r, "ownKeys", 1, |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let target = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                _ => return Err(ctx.type_error("Reflect.ownKeys called on non-object")),
            };
            let keys = crate::ops::own_keys(ctx, &target)?;
            let items: Vec<Value> = keys.into_iter().map(|k| match k {
                PropKey::Str(s) => Value::String(s),
                PropKey::Sym(s) => Value::Symbol(s),
            }).collect();
            Ok(Value::Object(ctx.new_array(items)))
        });

        rmethod!(ctx, r, "deleteProperty", 2, |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let target = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                _ => return Err(ctx.type_error("Reflect.deleteProperty called on non-object")),
            };
            let key = crate::ops::to_property_key(ctx, args.get(1).cloned().unwrap_or(Value::Undefined))?;
            crate::ops::delete_prop(ctx, &target, &key).map(Value::Bool)
        });

        rmethod!(ctx, r, "apply", 3, |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let f = args.first().cloned().unwrap_or(Value::Undefined);
            let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
            let call_args = match args.get(2) {
                Some(Value::Object(o)) => crate::builtins::array::dense_elements(ctx, o),
                _ => Vec::new(),
            };
            ctx.call_value(f, this_arg, call_args)
        });

        // Reflect.defineProperty(target, key, desc) -> boolean
        rmethod!(ctx, r, "defineProperty", 3, |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let target = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                _ => return Ok(Value::Bool(false)),
            };
            let key = match crate::ops::to_property_key(ctx, args.get(1).cloned().unwrap_or(Value::Undefined)) {
                Ok(k) => k,
                Err(_) => return Ok(Value::Bool(false)),
            };
            let desc = match args.get(2) {
                Some(Value::Object(d)) => d.clone(),
                _ => return Ok(Value::Bool(false)),
            };
            let get = crate::ops::get_prop(ctx, &desc, &PropKey::from_str("get"))?;
            let set = crate::ops::get_prop(ctx, &desc, &PropKey::from_str("set"))?;
            let value = crate::ops::get_prop(ctx, &desc, &PropKey::from_str("value"))?;
            let writable = crate::ops::get_prop(ctx, &desc, &PropKey::from_str("writable"))?;
            let enumerable = crate::ops::get_prop(ctx, &desc, &PropKey::from_str("enumerable"))?;
            let configurable = crate::ops::get_prop(ctx, &desc, &PropKey::from_str("configurable"))?;
            let prop = if get.is_callable() || set.is_callable() {
                Prop {
                    value: Value::Undefined,
                    get: if get.is_callable() { Some(get) } else { None },
                    set: if set.is_callable() { Some(set) } else { None },
                    writable: false,
                    enumerable: enumerable.to_boolean(),
                    configurable: configurable.to_boolean(),
                }
            } else {
                Prop::data(value, writable.to_boolean(), enumerable.to_boolean(), configurable.to_boolean())
            };
            target.borrow_mut().props.set(key, prop);
            Ok(Value::Bool(true))
        });

        // Reflect.getOwnPropertyDescriptor(target, key) -> descriptor | undefined
        rmethod!(ctx, r, "getOwnPropertyDescriptor", 2, |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let target = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                _ => return Ok(Value::Undefined),
            };
            let key = match crate::ops::to_property_key(ctx, args.get(1).cloned().unwrap_or(Value::Undefined)) {
                Ok(k) => k,
                Err(_) => return Ok(Value::Undefined),
            };
            let prop = target.borrow().props.get(&key).cloned();
            match prop {
                Some(p) => {
                    let d = ctx.new_array(vec![]);
                    if p.is_accessor() {
                        d.borrow_mut().props.set(PropKey::from_str("get"), Prop::data(p.get.clone().unwrap_or(Value::Undefined), true, true, true));
                        d.borrow_mut().props.set(PropKey::from_str("set"), Prop::data(p.set.clone().unwrap_or(Value::Undefined), true, true, true));
                    } else {
                        d.borrow_mut().props.set(PropKey::from_str("value"), Prop::data(p.value.clone(), true, true, true));
                        d.borrow_mut().props.set(PropKey::from_str("writable"), Prop::data(Value::Bool(p.writable), true, true, true));
                    }
                    d.borrow_mut().props.set(PropKey::from_str("enumerable"), Prop::data(Value::Bool(p.enumerable), true, true, true));
                    d.borrow_mut().props.set(PropKey::from_str("configurable"), Prop::data(Value::Bool(p.configurable), true, true, true));
                    Ok(Value::Object(d))
                }
                None => Ok(Value::Undefined),
            }
        });

        // Reflect.getPrototypeOf(target)
        rmethod!(ctx, r, "getPrototypeOf", 1, |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let target = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                _ => return Err(ctx.type_error("Reflect.getPrototypeOf called on non-object")),
            };
            let proto = target.borrow().prototype.clone();
            Ok(proto.map(Value::Object).unwrap_or(Value::Null))
        });

        // Reflect.setPrototypeOf(target, proto) -> boolean
        rmethod!(ctx, r, "setPrototypeOf", 2, |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let target = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                _ => return Ok(Value::Bool(false)),
            };
            let proto = match args.get(1) {
                Some(Value::Object(o)) => Some(o.clone()),
                Some(Value::Null) | None => None,
                _ => return Ok(Value::Bool(false)),
            };
            target.borrow_mut().prototype = proto;
            Ok(Value::Bool(true))
        });
    }
}
