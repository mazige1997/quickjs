//! Object builtin (js_object.c equivalent).

use crate::error::JsResult;
use crate::realm::Context;
use crate::value::*;
use std::rc::Rc;


/// 把属性槽转成 JS descriptor 对象（getOwnPropertyDescriptor 用）。
fn prop_to_descriptor(ctx: &mut Context, p: &Prop) -> Value {
    let o = ctx.new_array(vec![]);
    if p.is_accessor() {
        o.borrow_mut().props.set(
            PropKey::from_str("get"),
            Prop::data(p.get.clone().unwrap_or(Value::Undefined), true, true, true),
        );
        o.borrow_mut().props.set(
            PropKey::from_str("set"),
            Prop::data(p.set.clone().unwrap_or(Value::Undefined), true, true, true),
        );
        o.borrow_mut().props.set(
            PropKey::from_str("enumerable"),
            Prop::data(Value::Bool(p.enumerable), true, true, true),
        );
        o.borrow_mut().props.set(
            PropKey::from_str("configurable"),
            Prop::data(Value::Bool(p.configurable), true, true, true),
        );
    } else {
        o.borrow_mut().props.set(
            PropKey::from_str("value"),
            Prop::data(p.value.clone(), true, true, true),
        );
        o.borrow_mut().props.set(
            PropKey::from_str("writable"),
            Prop::data(Value::Bool(p.writable), true, true, true),
        );
        o.borrow_mut().props.set(
            PropKey::from_str("enumerable"),
            Prop::data(Value::Bool(p.enumerable), true, true, true),
        );
        o.borrow_mut().props.set(
            PropKey::from_str("configurable"),
            Prop::data(Value::Bool(p.configurable), true, true, true),
        );
    }
    Value::Object(o)
}

/// 从参数取 Object，非对象用 ToObject 包装；null/undefined 返回 None。
fn arg_object(ctx: &mut Context, v: &Value) -> Option<Obj> {
    match v {
        Value::Object(o) => Some(o.clone()),
        Value::Undefined | Value::Null => None,
        other => Some(crate::ops::to_object(ctx, other.clone()).ok()?),
    }
}

pub fn install(ctx: &mut Context, object_proto: &Obj) {
    let proto = object_proto.clone();

    // __proto__ accessor
    let getter = ctx.new_native_fn("get __proto__", 0, Rc::new(
        |_ctx: &mut Context, this: Value, _args: Vec<Value>| {
            match this {
                Value::Object(o) => Ok(o
                    .borrow()
                    .prototype
                    .clone()
                    .map(Value::Object)
                    .unwrap_or(Value::Null)),
                _ => Ok(Value::Null),
            }
        },
    ));
    let setter = ctx.new_native_fn("set __proto__", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let target = match &this {
                Value::Object(o) => o.clone(),
                _ => return Ok(Value::Undefined),
            };
            let proto = match args.first() {
                Some(Value::Object(p)) => Some(p.clone()),
                Some(v) if v.is_nullish() => None,
                _ => return Ok(Value::Undefined),
            };
            // prototype cycle check
            if let Some(p) = &proto {
                let mut cur = Some(p.clone());
                while let Some(c) = cur {
                    if c.ptr_eq(&target) {
                        return Err(ctx.type_error("Cyclic __proto__ value must be an object"));
                    }
                    cur = c.borrow().prototype.clone();
                }
            }
            target.borrow_mut().prototype = proto;
            Ok(Value::Undefined)
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("__proto__"),
        Prop {
            value: Value::Undefined,
            get: Some(getter),
            set: Some(setter),
            writable: false,
            enumerable: false,
            configurable: true,
        },
    );

    // hasOwnProperty
    let hop = ctx.new_native_fn("hasOwnProperty", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let key = match args.first() {
                Some(v) => crate::ops::to_property_key(ctx, v.clone())?,
                None => return Ok(Value::Bool(false)),
            };
            match this {
                Value::Object(o) => Ok(Value::Bool(o.borrow().props.contains(&key))),
                other => {
                    let o = crate::ops::to_object(ctx, other)?;
                    let has = o.borrow().props.contains(&key);
                    Ok(Value::Bool(has))
                }
            }
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("hasOwnProperty"),
        Prop::data(hop, true, false, true),
    );

    // isPrototypeOf
    let ispo = ctx.new_native_fn("isPrototypeOf", 1, Rc::new(
        |_ctx: &mut Context, this: Value, args: Vec<Value>| {
            let self_o = match &this {
                Value::Object(o) => Some(o.clone()),
                _ => None,
            };
            if let (Some(self_o), Some(Value::Object(other))) = (self_o, args.first()) {
                let mut cur = other.borrow().prototype.clone();
                while let Some(p) = cur {
                    if p.ptr_eq(&self_o) {
                        return Ok(Value::Bool(true));
                    }
                    cur = p.borrow().prototype.clone();
                }
            }
            Ok(Value::Bool(false))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("isPrototypeOf"),
        Prop::data(ispo, true, false, true),
    );

    // propertyIsEnumerable
    let pie = ctx.new_native_fn("propertyIsEnumerable", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let key = match args.first() {
                Some(v) => crate::ops::to_property_key(ctx, v.clone())?,
                None => return Ok(Value::Bool(false)),
            };
            let this_o = match this {
                Value::Object(o) => Some(o),
                other => crate::ops::to_object(ctx, other).ok(),
            };
            match this_o {
                Some(o) => Ok(Value::Bool(
                    o.borrow().props.get(&key).map(|p| p.enumerable).unwrap_or(false),
                )),
                None => Ok(Value::Bool(false)),
            }
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("propertyIsEnumerable"),
        Prop::data(pie, true, false, true),
    );

    // toString
    let tostr = ctx.new_native_fn("toString", 0, Rc::new(
        |ctx: &mut Context, this: Value, _args: Vec<Value>| {
            let tag = match &this {
                Value::Undefined => return Ok(Value::str("[object Undefined]")),
                Value::Null => return Ok(Value::str("[object Null]")),
                Value::Object(o) => {
                    let stt = PropKey::Sym(ctx.well_known.to_string_tag.clone());
                    let t = crate::ops::get_prop(ctx, o, &stt)?;
                    match t {
                        Value::String(s) => s.to_string_lossy(),
                        _ => match o.borrow().class {
                            ClassTag::Array => "Array".to_string(),
                            ClassTag::Function => "Function".to_string(),
                            ClassTag::Error => "Error".to_string(),
                            ClassTag::Arguments => "Arguments".to_string(),
                            ClassTag::RegExp => "RegExp".to_string(),
                            ClassTag::Date => "Date".to_string(),
                            ClassTag::Map => "Map".to_string(),
                            ClassTag::Set => "Set".to_string(),
                            ClassTag::WeakMap => "WeakMap".to_string(),
                            ClassTag::WeakSet => "WeakSet".to_string(),
                            ClassTag::Promise => "Promise".to_string(),
                            ClassTag::String => "String".to_string(),
                            ClassTag::Number => "Number".to_string(),
                            ClassTag::Boolean => "Boolean".to_string(),
                            ClassTag::Symbol => "Symbol".to_string(),
                            ClassTag::Generator => "Generator".to_string(),
                            _ => "Object".to_string(),
                        },
                    }
                }
                other => {
                    let o = crate::ops::to_object(ctx, other.clone())?;
                    let ob = o.borrow();
                    match ob.class {
                        ClassTag::String => "String".to_string(),
                        ClassTag::Number => "Number".to_string(),
                        ClassTag::Boolean => "Boolean".to_string(),
                        ClassTag::Symbol => "Symbol".to_string(),
                        _ => "Object".to_string(),
                    }
                }
            };
            Ok(Value::str(&format!("[object {}]", tag)))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("toString"),
        Prop::data(tostr, true, false, true),
    );

    // valueOf
    let value_of = ctx.new_native_fn("valueOf", 0, Rc::new(
        |_ctx: &mut Context, this: Value, _args: Vec<Value>| Ok(this),
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("valueOf"),
        Prop::data(value_of, true, false, true),
    );

    // Object constructor
    let ctor = ctx.intrinsics.object_ctor.clone();
    let ctor_obj = ctor.clone();
    ctor_obj.borrow_mut().slots = Slots::Function(FunctionData {
        name: JsString::from_str("Object"),
        length: 1,
        kind: FunctionKind::Native(Rc::new(
            |ctx: &mut Context, this: Value, args: Vec<Value>| {
                match args.first() {
                    None | Some(Value::Undefined) | Some(Value::Null) => {
                        Ok(Value::Object(ctx.new_object()))
                    }
                    Some(v) => Ok(v.clone()),
                }
                .map(|v| {
                    let _ = this;
                    v
                })
            },
        )),
    });
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("prototype"),
        Prop::data(Value::Object(proto.clone()), false, false, false),
    );

    // Object.keys / values / entries / assign / freeze / is / create / getPrototypeOf
    let keys_fn = ctx.new_native_fn("keys", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let o = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                Some(v) => crate::ops::to_object(ctx, v.clone())?,
                None => return Ok(Value::Object(ctx.new_array(vec![]))),
            };
            let keys = crate::ops::own_enumerable_string_keys(ctx, &o)?;
            let items: Vec<Value> = keys.into_iter().map(|k| Value::String(k.to_js_string())).collect();
            Ok(Value::Object(ctx.new_array(items)))
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("keys"),
        Prop::data(keys_fn, true, false, true),
    );

    let values_fn = ctx.new_native_fn("values", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let o = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                Some(v) => crate::ops::to_object(ctx, v.clone())?,
                None => return Ok(Value::Object(ctx.new_array(vec![]))),
            };
            let keys = crate::ops::own_enumerable_string_keys(ctx, &o)?;
            let mut items = Vec::new();
            for k in keys {
                items.push(crate::ops::get_prop(ctx, &o, &k)?);
            }
            Ok(Value::Object(ctx.new_array(items)))
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("values"),
        Prop::data(values_fn, true, false, true),
    );

    let entries_fn = ctx.new_native_fn("entries", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let o = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                Some(v) => crate::ops::to_object(ctx, v.clone())?,
                None => return Ok(Value::Object(ctx.new_array(vec![]))),
            };
            let keys = crate::ops::own_enumerable_string_keys(ctx, &o)?;
            let mut items = Vec::new();
            for k in keys {
                let v = crate::ops::get_prop(ctx, &o, &k)?;
                items.push(Value::Object(ctx.new_array(vec![
                    Value::String(k.to_js_string()),
                    v,
                ])));
            }
            Ok(Value::Object(ctx.new_array(items)))
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("entries"),
        Prop::data(entries_fn, true, false, true),
    );

    let assign_fn = ctx.new_native_fn("assign", 2, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let target = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                Some(v) => crate::ops::to_object(ctx, v.clone())?,
                None => return Err(ctx.type_error("Cannot convert undefined to object")),
            };
            for src in args.iter().skip(1) {
                if src.is_nullish() {
                    continue;
                }
                let so = crate::ops::to_object(ctx, src.clone())?;
                let keys = crate::ops::own_enumerable_string_keys(ctx, &so)?;
                for k in keys {
                    let v = crate::ops::get_prop(ctx, &so, &k)?;
                    crate::ops::set_value(ctx, Value::Object(target.clone()), k, v)?;
                }
            }
            Ok(Value::Object(target))
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("assign"),
        Prop::data(assign_fn, true, false, true),
    );

    let freeze_fn = ctx.new_native_fn("freeze", 1, Rc::new(
        |_ctx: &mut Context, _this: Value, args: Vec<Value>| {
            if let Some(Value::Object(o)) = args.first() {
                let mut b = o.borrow_mut();
                b.extensible = false;
                let keys: Vec<PropKey> = b.props.keys();
                for k in keys {
                    if let Some(p) = b.props.get_mut(&k) {
                        p.writable = false;
                        p.configurable = false;
                    }
                }
            }
            Ok(args.first().cloned().unwrap_or(Value::Undefined))
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("freeze"),
        Prop::data(freeze_fn, true, false, true),
    );

    let is_frozen_fn = ctx.new_native_fn("isFrozen", 1, Rc::new(
        |_ctx: &mut Context, _this: Value, args: Vec<Value>| {
            match args.first() {
                Some(Value::Object(o)) => {
                    let b = o.borrow();
                    let frozen = !b.extensible
                        && b.props.iter().all(|(_, p)| !p.writable && !p.configurable);
                    Ok(Value::Bool(frozen))
                }
                _ => Ok(Value::Bool(true)),
            }
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("isFrozen"),
        Prop::data(is_frozen_fn, true, false, true),
    );

    // Object.preventExtensions(O) -> O
    let prevent_ext_fn = ctx.new_native_fn("preventExtensions", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let v = args.first().cloned().unwrap_or(Value::Undefined);
            if let Some(o) = arg_object(ctx, &v) {
                o.borrow_mut().extensible = false;
            }
            Ok(v)
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("preventExtensions"),
        Prop::data(prevent_ext_fn, true, false, true),
    );

    // Object.isExtensible(O) -> boolean
    let is_ext_fn = ctx.new_native_fn("isExtensible", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let v = args.first().cloned().unwrap_or(Value::Undefined);
            let ext = match arg_object(ctx, &v) {
                Some(o) => o.borrow().extensible,
                None => false,
            };
            Ok(Value::Bool(ext))
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("isExtensible"),
        Prop::data(is_ext_fn, true, false, true),
    );

    // Object.seal(O) -> O（extensible=false 且所有属性 configurable=false）
    let seal_fn = ctx.new_native_fn("seal", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let v = args.first().cloned().unwrap_or(Value::Undefined);
            if let Some(o) = arg_object(ctx, &v) {
                let mut b = o.borrow_mut();
                b.extensible = false;
                let keys: Vec<PropKey> = b.props.keys();
                for k in keys {
                    if let Some(prop) = b.props.get_mut(&k) {
                        prop.configurable = false;
                    }
                }
                // dense 数组元素也是属性，但数组元素的 configurable 由结构决定，
                // 这里只置 extensible=false（isSealed 对 dense 元素视为不可配置）。
            }
            Ok(v)
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("seal"),
        Prop::data(seal_fn, true, false, true),
    );

    // Object.isSealed(O) -> boolean
    let is_sealed_fn = ctx.new_native_fn("isSealed", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let v = args.first().cloned().unwrap_or(Value::Undefined);
            let sealed = match arg_object(ctx, &v) {
                Some(o) => {
                    let b = o.borrow();
                    !b.extensible && b.props.iter().all(|(_, prop)| !prop.configurable)
                }
                None => true,
            };
            Ok(Value::Bool(sealed))
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("isSealed"),
        Prop::data(is_sealed_fn, true, false, true),
    );

    // Object.getOwnPropertyDescriptor(O, prop) -> descriptor | undefined
    let get_own_desc_fn = ctx.new_native_fn("getOwnPropertyDescriptor", 2, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let v = args.first().cloned().unwrap_or(Value::Undefined);
            let key_val = args.get(1).cloned().unwrap_or(Value::Undefined);
            let o = match arg_object(ctx, &v) {
                Some(o) => o,
                None => return Ok(Value::Undefined),
            };
            let key = match crate::ops::to_property_key(ctx, key_val) {
                Ok(k) => k,
                Err(_) => return Ok(Value::Undefined),
            };
            // dense 数组元素
            if let PropKey::Str(k) = &key {
                if let Some(idx) = k.array_index() {
                    let b = o.borrow();
                    if let Slots::ArrayElements(dense) = &b.slots {
                        let d = dense.borrow();
                        if (idx as usize) < d.len() {
                            if let Some(val) = d[idx as usize].clone() {
                                let fake = Prop::data(val, true, true, true);
                                return Ok(prop_to_descriptor(ctx, &fake));
                            }
                        }
                    }
                }
            }
            let prop = o.borrow().props.get(&key).cloned();
            match prop {
                Some(prop) => Ok(prop_to_descriptor(ctx, &prop)),
                None => Ok(Value::Undefined),
            }
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("getOwnPropertyDescriptor"),
        Prop::data(get_own_desc_fn, true, false, true),
    );

    // Object.getOwnPropertyDescriptors(O) -> { key: descriptor, ... }
    let get_own_descs_fn = ctx.new_native_fn("getOwnPropertyDescriptors", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let v = args.first().cloned().unwrap_or(Value::Undefined);
            let o = match arg_object(ctx, &v) {
                Some(o) => o,
                None => return Ok(Value::Undefined),
            };
            let out = ctx.new_array(vec![]);
            let keys: Vec<PropKey> = o.borrow().props.keys();
            for k in keys {
                if let Some(prop) = o.borrow().props.get(&k).cloned() {
                    let desc = prop_to_descriptor(ctx, &prop);
                    let name = k.to_js_string();
                    out.borrow_mut().props.set(
                        PropKey::Str(name),
                        Prop::data(desc, true, true, true),
                    );
                }
            }
            Ok(Value::Object(out))
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("getOwnPropertyDescriptors"),
        Prop::data(get_own_descs_fn, true, false, true),
    );

    let is_fn = ctx.new_native_fn("is", 2, Rc::new(
        |_ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let a = args.first().cloned().unwrap_or(Value::Undefined);
            let b = args.get(1).cloned().unwrap_or(Value::Undefined);
            Ok(Value::Bool(a.same_value(&b)))
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("is"),
        Prop::data(is_fn, true, false, true),
    );

    let create_fn = ctx.new_native_fn("create", 2, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let proto = match args.first() {
                Some(Value::Object(p)) => Some(p.clone()),
                Some(Value::Null) => None,
                _ => return Err(ctx.type_error("Object prototype may only be an Object or null")),
            };
            let o = Obj::ordinary(proto, ClassTag::Object);
            if let Some(Value::Object(props)) = args.get(1) {
                let keys = crate::ops::own_keys(ctx, props)?;
                for k in keys {
                    let p = props.borrow().props.get(&k).cloned();
                    if let Some(p) = p {
                        if p.is_accessor() {
                            o.borrow_mut().props.set(
                                k,
                                Prop {
                                    value: Value::Undefined,
                                    get: p.get,
                                    set: p.set,
                                    writable: false,
                                    enumerable: p.enumerable,
                                    configurable: p.configurable,
                                },
                            );
                        } else {
                            o.borrow_mut().props.set(k, p);
                        }
                    }
                }
            }
            Ok(Value::Object(o))
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("create"),
        Prop::data(create_fn, true, false, true),
    );

    let get_proto_fn = ctx.new_native_fn("getPrototypeOf", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let o = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                Some(v) => crate::ops::to_object(ctx, v.clone())?,
                None => return Err(ctx.type_error("Cannot convert undefined to object")),
            };
            let proto = o.borrow().prototype.clone();
            Ok(proto.map(Value::Object).unwrap_or(Value::Null))
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("getPrototypeOf"),
        Prop::data(get_proto_fn, true, false, true),
    );

    let set_proto_fn = ctx.new_native_fn("setPrototypeOf", 2, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let o = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                Some(v) => crate::ops::to_object(ctx, v.clone())?,
                None => return Err(ctx.type_error("Cannot convert undefined to object")),
            };
            let proto = match args.get(1) {
                Some(Value::Object(p)) => Some(p.clone()),
                Some(Value::Null) => None,
                _ => return Ok(Value::Object(o)),
            };
            o.borrow_mut().prototype = proto;
            Ok(Value::Object(o))
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("setPrototypeOf"),
        Prop::data(set_proto_fn, true, false, true),
    );

    let define_fn = ctx.new_native_fn("defineProperty", 3, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let o = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                _ => return Err(ctx.type_error("Object.defineProperty called on non-object")),
            };
            let key = match args.get(1) {
                Some(v) => crate::ops::to_property_key(ctx, v.clone())?,
                None => return Err(ctx.type_error("property key required")),
            };
            let desc = match args.get(2) {
                Some(Value::Object(d)) => d.clone(),
                _ => return Err(ctx.type_error("property description must be an object")),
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
            o.borrow_mut().props.set(key, prop);
            Ok(Value::Object(o))
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("defineProperty"),
        Prop::data(define_fn, true, false, true),
    );

    let define_props_fn = ctx.new_native_fn("defineProperties", 2, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let o = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                _ => return Err(ctx.type_error("Object.defineProperties called on non-object")),
            };
            if let Some(Value::Object(props)) = args.get(1) {
                let keys = crate::ops::own_enumerable_string_keys(ctx, props)?;
                for k in keys {
                    let desc = crate::ops::get_prop(ctx, props, &k)?;
                    if let Value::Object(d) = desc {
                        let value = crate::ops::get_prop(ctx, &d, &PropKey::from_str("value"))?;
                        let enumerable =
                            crate::ops::get_prop(ctx, &d, &PropKey::from_str("enumerable"))?;
                        o.borrow_mut().props.set(
                            k,
                            Prop::data(value, true, enumerable.to_boolean(), true),
                        );
                    }
                }
            }
            Ok(Value::Object(o))
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("defineProperties"),
        Prop::data(define_props_fn, true, false, true),
    );

    let get_own_names_fn = ctx.new_native_fn("getOwnPropertyNames", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let o = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                Some(v) => crate::ops::to_object(ctx, v.clone())?,
                None => return Ok(Value::Object(ctx.new_array(vec![]))),
            };
            let keys = crate::ops::own_keys(ctx, &o)?;
            let items: Vec<Value> = keys
                .into_iter()
                .filter_map(|k| match k {
                    PropKey::Str(s) => Some(Value::String(s)),
                    PropKey::Sym(_) => None,
                })
                .collect();
            Ok(Value::Object(ctx.new_array(items)))
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("getOwnPropertyNames"),
        Prop::data(get_own_names_fn, true, false, true),
    );

    let get_own_symbols_fn = ctx.new_native_fn("getOwnPropertySymbols", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let o = match args.first() {
                Some(Value::Object(o)) => o.clone(),
                _ => return Ok(Value::Object(ctx.new_array(vec![]))),
            };
            let keys = crate::ops::own_keys(ctx, &o)?;
            let items: Vec<Value> = keys
                .into_iter()
                .filter_map(|k| match k {
                    PropKey::Sym(s) => Some(Value::Symbol(s)),
                    PropKey::Str(_) => None,
                })
                .collect();
            Ok(Value::Object(ctx.new_array(items)))
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("getOwnPropertySymbols"),
        Prop::data(get_own_symbols_fn, true, false, true),
    );

    let from_entries_fn = ctx.new_native_fn("fromEntries", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let src = args.first().cloned().unwrap_or(Value::Undefined);
            let iter = crate::ops::get_iterator(ctx, src, false)?;
            let result = ctx.new_object();
            loop {
                let r = crate::ops::iterator_next(ctx, &iter, None)?;
                if crate::ops::iter_result_done(ctx, &r)? {
                    break;
                }
                let item = crate::ops::iter_result_value(ctx, &r)?;
                let pair = match item {
                    Value::Object(p) => p,
                    _ => return Err(ctx.type_error("Iterator value is not an entry object")),
                };
                let k = crate::ops::get_prop(ctx, &pair, &PropKey::from_str("0"))?;
                let v = crate::ops::get_prop(ctx, &pair, &PropKey::from_str("1"))?;
                let key = crate::ops::to_property_key(ctx, k)?;
                result.borrow_mut().props.set(key, Prop::data(v, true, true, true));
            }
            Ok(Value::Object(result))
        },
    ));
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("fromEntries"),
        Prop::data(from_entries_fn, true, false, true),
    );
}
