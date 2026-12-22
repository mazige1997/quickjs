//! Map / Set / WeakMap / WeakSet builtins (js_map.c equivalent).
//! Entries stored in insertion-ordered Vec with SameValueZero keys.

use crate::error::JsResult;
use crate::realm::Context;
use crate::value::*;
use std::cell::RefCell;
use std::rc::Rc;

fn same_key(ctx: &mut Context, a: &Value, b: &Value) -> JsResult<bool> {
    // SameValueZero with NaN support; -0 equals +0
    Ok(a.same_value_zero(b))
}

pub fn install(ctx: &mut Context) {
    install_map(ctx);
    install_set(ctx);
    install_weak(ctx);
}

fn install_map(ctx: &mut Context) {
    let proto = ctx.intrinsics.map_proto.clone();
    let ctor = ctx.intrinsics.map_ctor.clone();

    ctor.borrow_mut().slots = Slots::Function(FunctionData {
        name: JsString::from_str("Map"),
        length: 0,
        kind: FunctionKind::Native(Rc::new(
            |ctx: &mut Context, _this: Value, args: Vec<Value>| {
                let m = Obj::ordinary(Some(ctx.intrinsics.map_proto.clone()), ClassTag::Map);
                m.borrow_mut().slots = Slots::Map(RefCell::new(Vec::new()));
                let m = Value::Object(m);
                if let Some(Value::Object(src)) = args.first() {
                    if src.borrow().class == ClassTag::Array {
                        for item in crate::builtins::array::dense_elements(ctx, src) {
                            if let Value::Object(pair) = item {
                                let k = crate::ops::get_prop(ctx, &pair, &PropKey::from_str("0"))?;
                                let v = crate::ops::get_prop(ctx, &pair, &PropKey::from_str("1"))?;
                                map_set_impl(ctx, &m.as_object().expect("map"), k, v)?;
                            }
                        }
                    } else {
                        let iter = crate::ops::get_iterator(ctx, m.clone(), false)?;
                        let _ = iter;
                        // fall back to generic iteration
                        let iter = crate::ops::get_iterator(ctx, Value::Object(src.clone()), false)?;
                        loop {
                            let r = crate::ops::iterator_next(ctx, &iter, None)?;
                            if crate::ops::iter_result_done(ctx, &r)? {
                                break;
                            }
                            let item = crate::ops::iter_result_value(ctx, &r)?;
                            if let Value::Object(pair) = item {
                                let k = crate::ops::get_prop(ctx, &pair, &PropKey::from_str("0"))?;
                                let v = crate::ops::get_prop(ctx, &pair, &PropKey::from_str("1"))?;
                                map_set_impl(ctx, &m.as_object().expect("map"), k, v)?;
                            } else {
                                return Err(ctx.type_error("Iterator value is not an entry object"));
                            }
                        }
                    }
                }
                Ok(m)
            },
        )),
    });
    ctor.borrow_mut().props.set(
        PropKey::from_str("prototype"),
        Prop::data(Value::Object(proto.clone()), false, false, false),
    );

    macro_rules! mmethod {
        ($ctx:expr, $proto:expr, $name:expr, $arity:expr, $f:expr) => {{
            let f = $ctx.new_native_fn($name, $arity, Rc::new($f));
            $proto.borrow_mut().props.set(
                PropKey::from_str($name),
                Prop::data(f, true, false, true),
            );
        }};
    }

    mmethod!(ctx, proto, "set", 2, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let m = this_map(ctx, &this)?;
        map_set_impl(ctx, &m, args.first().cloned().unwrap_or(Value::Undefined), args.get(1).cloned().unwrap_or(Value::Undefined))?;
        Ok(this)
    });

    mmethod!(ctx, proto, "get", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let m = this_map(ctx, &this)?;
        let k = args.first().cloned().unwrap_or(Value::Undefined);
        let entries = map_entries(&m);
        for (ek, ev) in entries {
            if same_key(ctx, &ek, &k)? {
                return Ok(ev);
            }
        }
        Ok(Value::Undefined)
    });

    mmethod!(ctx, proto, "has", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let m = this_map(ctx, &this)?;
        let k = args.first().cloned().unwrap_or(Value::Undefined);
        let entries = map_entries(&m);
        for (ek, _) in entries {
            if same_key(ctx, &ek, &k)? {
                return Ok(Value::Bool(true));
            }
        }
        Ok(Value::Bool(false))
    });

    mmethod!(ctx, proto, "delete", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let m = this_map(ctx, &this)?;
        let k = args.first().cloned().unwrap_or(Value::Undefined);
        let entries = map_entries(&m);
        for (i, (ek, _)) in entries.iter().enumerate() {
            if same_key(ctx, ek, &k)? {
                if let Slots::Map(cell) = &m.borrow().slots {
                    cell.borrow_mut().remove(i);
                }
                return Ok(Value::Bool(true));
            }
        }
        Ok(Value::Bool(false))
    });

    mmethod!(ctx, proto, "clear", 0, |_ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let m = this_map(_ctx, &this)?;
        if let Slots::Map(cell) = &m.borrow().slots {
            cell.borrow_mut().clear();
        }
        Ok(Value::Undefined)
    });

    mmethod!(ctx, proto, "size", 0, |_ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let m = this_map(_ctx, &this)?;
        Ok(Value::int(map_entries(&m).len() as i64))
    });

    mmethod!(ctx, proto, "forEach", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let m = this_map(ctx, &this)?;
        let f = match args.first() {
            Some(v) if v.is_callable() => v.clone(),
            _ => return Err(ctx.type_error("undefined is not a function")),
        };
        let entries = map_entries(&m);
        for (k, v) in entries {
            ctx.call_value(f.clone(), Value::Undefined, vec![v, k, this.clone()])?;
        }
        Ok(Value::Undefined)
    });

    mmethod!(ctx, proto, "keys", 0, |ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let m = this_map(ctx, &this)?;
        let items: Vec<Value> = map_entries(&m).into_iter().map(|(k, _)| k).collect();
        Ok(Value::Object(make_array_iter(ctx, items)))
    });

    mmethod!(ctx, proto, "values", 0, |ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let m = this_map(ctx, &this)?;
        let items: Vec<Value> = map_entries(&m).into_iter().map(|(_, v)| v).collect();
        Ok(Value::Object(make_array_iter(ctx, items)))
    });

    mmethod!(ctx, proto, "entries", 0, |ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let m = this_map(ctx, &this)?;
        let items: Vec<Value> = map_entries(&m)
            .into_iter()
            .map(|(k, v)| Value::Object(ctx.new_array(vec![k, v])))
            .collect();
        Ok(Value::Object(make_array_iter(ctx, items)))
    });

    let entries_v = proto.borrow().props.get(&PropKey::from_str("entries")).map(|p| p.value.clone()).unwrap_or(Value::Undefined);
    proto.borrow_mut().props.set(
        PropKey::Sym(ctx.well_known.iterator.clone()),
        Prop::data(entries_v, true, false, true),
    );
    proto.borrow_mut().props.set(
        PropKey::Sym(ctx.well_known.to_string_tag.clone()),
        Prop::data(Value::str("Map"), false, false, true),
    );
}

fn this_map(ctx: &mut Context, this: &Value) -> JsResult<Obj> {
    match this {
        Value::Object(o) if o.borrow().class == ClassTag::Map => Ok(o.clone()),
        _ => Err(ctx.type_error("Method Map.prototype called on incompatible receiver")),
    }
}

pub fn map_entries_pub(ctx: &mut Context, m: &Obj) -> Vec<(Value, Value)> {
    let _ = ctx;
    map_entries(m)
}

fn map_entries(m: &Obj) -> Vec<(Value, Value)> {
    match &m.borrow().slots {
        Slots::Map(cell) => cell.borrow().clone(),
        _ => Vec::new(),
    }
}

fn map_set_impl(ctx: &mut Context, m: &Obj, k: Value, v: Value) -> JsResult<()> {
    if let Slots::Map(cell) = &m.borrow().slots {
        let mut entries = cell.borrow_mut();
        for (ek, ev) in entries.iter_mut() {
            if same_key(ctx, ek, &k)? {
                *ev = v;
                return Ok(());
            }
        }
        entries.push((k, v));
    }
    Ok(())
}

fn install_set(ctx: &mut Context) {
    let proto = ctx.intrinsics.set_proto.clone();
    let ctor = ctx.intrinsics.set_ctor.clone();

    ctor.borrow_mut().slots = Slots::Function(FunctionData {
        name: JsString::from_str("Set"),
        length: 0,
        kind: FunctionKind::Native(Rc::new(
            |ctx: &mut Context, _this: Value, args: Vec<Value>| {
                let s = Obj::ordinary(Some(ctx.intrinsics.set_proto.clone()), ClassTag::Set);
                s.borrow_mut().slots = Slots::Set(RefCell::new(Vec::new()));
                let s = Value::Object(s);
                if let Some(src) = args.first() {
                    let iter = crate::ops::get_iterator(ctx, src.clone(), false)?;
                    loop {
                        let r = crate::ops::iterator_next(ctx, &iter, None)?;
                        if crate::ops::iter_result_done(ctx, &r)? {
                            break;
                        }
                        let item = crate::ops::iter_result_value(ctx, &r)?;
                        set_add_impl(ctx, &s.as_object().expect("set"), item)?;
                    }
                }
                Ok(s)
            },
        )),
    });
    ctor.borrow_mut().props.set(
        PropKey::from_str("prototype"),
        Prop::data(Value::Object(proto.clone()), false, false, false),
    );

    macro_rules! smethod {
        ($ctx:expr, $proto:expr, $name:expr, $arity:expr, $f:expr) => {{
            let f = $ctx.new_native_fn($name, $arity, Rc::new($f));
            $proto.borrow_mut().props.set(
                PropKey::from_str($name),
                Prop::data(f, true, false, true),
            );
        }};
    }

    smethod!(ctx, proto, "add", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_set(ctx, &this)?;
        set_add_impl(ctx, &s, args.first().cloned().unwrap_or(Value::Undefined))?;
        Ok(this)
    });

    smethod!(ctx, proto, "has", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_set(ctx, &this)?;
        let k = args.first().cloned().unwrap_or(Value::Undefined);
        let items = set_items(&s);
        for item in items {
            if same_key(ctx, &item, &k)? {
                return Ok(Value::Bool(true));
            }
        }
        Ok(Value::Bool(false))
    });

    smethod!(ctx, proto, "delete", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_set(ctx, &this)?;
        let k = args.first().cloned().unwrap_or(Value::Undefined);
        let items = set_items(&s);
        for (i, item) in items.iter().enumerate() {
            if same_key(ctx, item, &k)? {
                if let Slots::Set(cell) = &s.borrow().slots {
                    cell.borrow_mut().remove(i);
                }
                return Ok(Value::Bool(true));
            }
        }
        Ok(Value::Bool(false))
    });

    smethod!(ctx, proto, "clear", 0, |_ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let s = this_set(_ctx, &this)?;
        if let Slots::Set(cell) = &s.borrow().slots {
            cell.borrow_mut().clear();
        }
        Ok(Value::Undefined)
    });

    smethod!(ctx, proto, "size", 0, |_ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let s = this_set(_ctx, &this)?;
        Ok(Value::int(set_items(&s).len() as i64))
    });

    smethod!(ctx, proto, "forEach", 1, |ctx: &mut Context, this: Value, args: Vec<Value>| {
        let s = this_set(ctx, &this)?;
        let f = match args.first() {
            Some(v) if v.is_callable() => v.clone(),
            _ => return Err(ctx.type_error("undefined is not a function")),
        };
        let items = set_items(&s);
        for v in items {
            ctx.call_value(f.clone(), Value::Undefined, vec![v.clone(), v, this.clone()])?;
        }
        Ok(Value::Undefined)
    });

    smethod!(ctx, proto, "values", 0, |ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let s = this_set(ctx, &this)?;
        Ok(Value::Object(make_array_iter(ctx, set_items(&s))))
    });
    let values_v = proto.borrow().props.get(&PropKey::from_str("values")).map(|p| p.value.clone()).unwrap_or(Value::Undefined);
    proto.borrow_mut().props.set(
        PropKey::from_str("keys"),
        Prop::data(values_v, true, false, true),
    );
    smethod!(ctx, proto, "entries", 0, |ctx: &mut Context, this: Value, _args: Vec<Value>| {
        let s = this_set(ctx, &this)?;
        let items: Vec<Value> = set_items(&s)
            .into_iter()
            .map(|v| Value::Object(ctx.new_array(vec![v.clone(), v])))
            .collect();
        Ok(Value::Object(make_array_iter(ctx, items)))
    });
    let values_v = proto.borrow().props.get(&PropKey::from_str("values")).map(|p| p.value.clone()).unwrap_or(Value::Undefined);
    proto.borrow_mut().props.set(
        PropKey::Sym(ctx.well_known.iterator.clone()),
        Prop::data(values_v, true, false, true),
    );
    proto.borrow_mut().props.set(
        PropKey::Sym(ctx.well_known.to_string_tag.clone()),
        Prop::data(Value::str("Set"), false, false, true),
    );
}

fn this_set(ctx: &mut Context, this: &Value) -> JsResult<Obj> {
    match this {
        Value::Object(o) if o.borrow().class == ClassTag::Set => Ok(o.clone()),
        _ => Err(ctx.type_error("Method Set.prototype called on incompatible receiver")),
    }
}

pub fn set_items_pub(_ctx: &mut Context, s: &Obj) -> Vec<Value> {
    set_items(s)
}

fn set_items(s: &Obj) -> Vec<Value> {
    match &s.borrow().slots {
        Slots::Set(cell) => cell.borrow().clone(),
        _ => Vec::new(),
    }
}

fn set_add_impl(ctx: &mut Context, s: &Obj, v: Value) -> JsResult<()> {
    if let Slots::Set(cell) = &s.borrow().slots {
        let mut items = cell.borrow_mut();
        for item in items.iter() {
            if same_key(ctx, item, &v)? {
                return Ok(());
            }
        }
        items.push(v);
    }
    Ok(())
}

/// Simple array iterator object (values).
pub fn make_array_iter(ctx: &mut Context, items: Vec<Value>) -> Obj {
    let proto = ctx.intrinsics.iter_proto.clone();
    let o = Obj::ordinary(Some(proto), ClassTag::InternalIter);
    o.borrow_mut().slots = Slots::InternalIter(RefCell::new((items, 0)));
    let next_fn = ctx.new_native_fn("next", 0, Rc::new(
        move |ctx: &mut Context, this: Value, _a: Vec<Value>| {
            let it = this.as_object().ok_or_else(|| ctx.type_error("not an iterator"))?;
            let (v, done) = match &it.borrow().slots {
                Slots::InternalIter(cell) => {
                    let mut d = cell.borrow_mut();
                    let i = d.1;
                    if i >= d.0.len() {
                        (Value::Undefined, true)
                    } else {
                        d.1 += 1;
                        (d.0[i].clone(), false)
                    }
                }
                _ => return Err(ctx.type_error("not an iterator")),
            };
            Ok(Value::Object(crate::ops::create_iter_result(ctx, v, done)))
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
    o
}

fn install_weak(ctx: &mut Context) {
    // WeakMap / WeakSet: keys tracked in a plain map keyed by object identity
    // (no GC integration — entries live for the realm lifetime)
    for (name, is_set) in [("WeakMap", false), ("WeakSet", true)] {
        let proto = if is_set {
            ctx.intrinsics.weakset_proto.clone()
        } else {
            ctx.intrinsics.weakmap_proto.clone()
        };
        let ctor = if is_set {
            ctx.intrinsics.weakset_ctor.clone()
        } else {
            ctx.intrinsics.weakmap_ctor.clone()
        };
        let ctor_obj = ctor.clone();
        let is_set_c = is_set;
        ctor_obj.borrow_mut().slots = Slots::Function(FunctionData {
            name: JsString::from_str(name),
            length: 0,
            kind: FunctionKind::Native(Rc::new(
                move |ctx: &mut Context, _t: Value, _args: Vec<Value>| {
                    let o = Obj::ordinary(
                        Some(ctx.intrinsics.weakmap_proto.clone()),
                        if is_set_c { ClassTag::WeakSet } else { ClassTag::WeakMap },
                    );
                    o.borrow_mut().slots = Slots::Map(RefCell::new(Vec::new()));
                    Ok(Value::Object(o))
                },
            )),
        });
        proto.borrow_mut().props.set(
            PropKey::Sym(ctx.well_known.to_string_tag.clone()),
            Prop::data(Value::str(name), false, false, true),
        );
        install_weak_methods(ctx, is_set);
    }
}

trait SameCtor {
    fn is_same(&self, other: &Obj) -> bool;
}

impl SameCtor for Obj {
    fn is_same(&self, other: &Obj) -> bool {
        self.ptr_eq(other)
    }
}

fn install_weak_methods(ctx: &mut Context, is_set: bool) {
    let proto = if is_set {
        ctx.intrinsics.weakset_proto.clone()
    } else {
        ctx.intrinsics.weakmap_proto.clone()
    };
    let cls = if is_set { ClassTag::WeakSet } else { ClassTag::WeakMap };

    let get_or_has = if is_set { "has" } else { "get" };
    let f = ctx.new_native_fn(get_or_has, 1, Rc::new(
        move |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let o = this_weak(ctx, &this, cls)?;
            let k = args.first().cloned().unwrap_or(Value::Undefined);
            let entries = weak_entries(ctx, &o);
            for (ek, ev) in entries {
                if ek.strict_equals(&k) {
                    return Ok(if is_set { Value::Bool(true) } else { ev });
                }
            }
            Ok(if is_set { Value::Bool(false) } else { Value::Undefined })
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str(get_or_has),
        Prop::data(f, true, false, true),
    );

    let setter_name = if is_set { "add" } else { "set" };
    let f = ctx.new_native_fn(setter_name, 2, Rc::new(
        move |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let o = this_weak(ctx, &this, cls)?;
            let k = args.first().cloned().unwrap_or(Value::Undefined);
            if !matches!(k, Value::Object(_)) {
                return Err(ctx.type_error("WeakMap key must be an object"));
            }
            let v = if is_set { Value::Undefined } else { args.get(1).cloned().unwrap_or(Value::Undefined) };
            if let Slots::Map(cell) = &o.borrow().slots {
                let mut entries = cell.borrow_mut();
                let mut found = false;
                for (ek, ev) in entries.iter_mut() {
                    if ek.strict_equals(&k) {
                        *ev = v.clone();
                        found = true;
                        break;
                    }
                }
                if !found {
                    entries.push((k, v));
                }
            }
            Ok(this)
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str(setter_name),
        Prop::data(f, true, false, true),
    );

    let f = ctx.new_native_fn("delete", 1, Rc::new(
        move |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let o = this_weak(ctx, &this, cls)?;
            let k = args.first().cloned().unwrap_or(Value::Undefined);
            if let Slots::Map(cell) = &o.borrow().slots {
                let mut entries = cell.borrow_mut();
                for (i, (ek, _)) in entries.iter().enumerate() {
                    if ek.strict_equals(&k) {
                        entries.remove(i);
                        return Ok(Value::Bool(true));
                    }
                }
            }
            Ok(Value::Bool(false))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("delete"),
        Prop::data(f, true, false, true),
    );
}

fn this_weak(ctx: &mut Context, this: &Value, cls: ClassTag) -> JsResult<Obj> {
    match this {
        Value::Object(o) if o.borrow().class == cls => Ok(o.clone()),
        _ => Err(ctx.type_error("incompatible receiver")),
    }
}

fn weak_entries(_ctx: &mut Context, o: &Obj) -> Vec<(Value, Value)> {
    match &o.borrow().slots {
        Slots::Map(cell) => cell.borrow().clone(),
        _ => Vec::new(),
    }
}
