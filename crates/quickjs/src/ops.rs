//! Abstract operations (ECMA-262 abstract ops; mirrors quickjs's
//! JS_ToNumber / JS_GetPropertyInternal etc).

use crate::builtins::number::{number_to_string, string_to_number};
use crate::error::JsResult;
use crate::realm::Context;
use crate::value::*;

// ---------------------------------------------------------------------------
// Type conversion
// ---------------------------------------------------------------------------

/// ToPrimitive with hint.
pub fn to_primitive(ctx: &mut Context, v: Value, hint: &str) -> JsResult<Value> {
    let obj = match &v {
        Value::Object(o) => o.clone(),
        _ => return Ok(v),
    };
    // @@toPrimitive
    let exotic = get_method(ctx, &obj, &PropKey::Sym(ctx.well_known.to_primitive.clone()))?;
    if let Some(f) = exotic {
        let hint_val = Value::str(hint);
        let r = ctx.call_value(f, Value::Object(obj.clone()), vec![hint_val])?;
        if !matches!(r, Value::Object(_)) {
            return Ok(r);
        }
        return Err(ctx.type_error("Cannot convert object to primitive value"));
    }
    let order: [&str; 2] = if hint == "number" {
        ["valueOf", "toString"]
    } else {
        ["toString", "valueOf"]
    };
    for name in order {
        let m = get_method(ctx, &obj, &PropKey::from_str(name))?;
        if let Some(f) = m {
            let r = ctx.call_value(f, Value::Object(obj.clone()), vec![])?;
            if !matches!(r, Value::Object(_)) {
                return Ok(r);
            }
        }
    }
    Err(ctx.type_error("Cannot convert object to primitive value"))
}

pub fn to_number(ctx: &mut Context, v: Value) -> JsResult<f64> {
    match v {
        Value::Undefined => Ok(f64::NAN),
        Value::Null => Ok(0.0),
        Value::Bool(b) => Ok(if b { 1.0 } else { 0.0 }),
        Value::Number(n) => Ok(n),
        Value::String(s) => Ok(string_to_number(&s.to_string_lossy())),
        Value::Symbol(_) => Err(ctx.type_error("Cannot convert a Symbol value to a number")),
        Value::Object(_) => {
            let prim = to_primitive(ctx, v, "number")?;
            to_number(ctx, prim)
        }
    }
}

pub fn to_string(ctx: &mut Context, v: Value) -> JsResult<JsString> {
    match v {
        Value::Undefined => Ok(JsString::from_str("undefined")),
        Value::Null => Ok(JsString::from_str("null")),
        Value::Bool(b) => Ok(JsString::from_str(if b { "true" } else { "false" })),
        Value::Number(n) => Ok(JsString::from_str(&number_to_string(n))),
        Value::String(s) => Ok(s),
        Value::Symbol(s) => Ok(symbol_to_string(&s)),
        Value::Object(_) => {
            let prim = to_primitive(ctx, v, "string")?;
            to_string(ctx, prim)
        }
    }
}

pub fn to_property_key(ctx: &mut Context, v: Value) -> JsResult<PropKey> {
    if let Value::Symbol(s) = v {
        return Ok(PropKey::Sym(s));
    }
    let s = to_string(ctx, v)?;
    Ok(PropKey::Str(s))
}

/// ToObject: wrap primitives.
pub fn to_object(ctx: &mut Context, v: Value) -> JsResult<Obj> {
    match v {
        Value::Object(o) => Ok(o),
        Value::Undefined | Value::Null => Err(ctx.type_error(&format!(
            "Cannot read properties of {} (reading 'x')",
            if matches!(v, Value::Null) { "null" } else { "undefined" }
        ))),
        Value::Bool(b) => {
            let o = Obj::ordinary(Some(ctx.intrinsics.boolean_proto.clone()), ClassTag::Boolean);
            o.borrow_mut().props.set(
                PropKey::from_str("primitiveValue"),
                Prop::data(Value::Bool(b), false, false, false),
            );
            Ok(o)
        }
        Value::Number(n) => {
            let o = Obj::ordinary(Some(ctx.intrinsics.number_proto.clone()), ClassTag::Number);
            o.borrow_mut().props.set(
                PropKey::from_str("primitiveValue"),
                Prop::data(Value::Number(n), false, false, false),
            );
            Ok(o)
        }
        Value::String(s) => {
            let o = Obj::ordinary(Some(ctx.intrinsics.string_proto.clone()), ClassTag::String);
            // expose length + indexed chars as exotic behavior via slots
            o.borrow_mut().slots = Slots::None;
            o.borrow_mut().props.set(
                PropKey::from_str("primitiveValue"),
                Prop::data(Value::String(s), false, false, false),
            );
            Ok(o)
        }
        Value::Symbol(s) => {
            let o = Obj::ordinary(Some(ctx.intrinsics.symbol_proto.clone()), ClassTag::Symbol);
            o.borrow_mut().props.set(
                PropKey::from_str("primitiveValue"),
                Prop::data(Value::Symbol(s), false, false, false),
            );
            Ok(o)
        }
    }
}

/// ToLength / ToIndex helper: integral clamped to [0, 2^53-1].
pub fn to_length(ctx: &mut Context, v: Value) -> JsResult<f64> {
    let n = to_number(ctx, v)?;
    if n.is_nan() || n <= 0.0 {
        return Ok(0.0);
    }
    let i = n.floor();
    if i >= 9007199254740991.0 {
        Ok(9007199254740991.0)
    } else {
        Ok(i)
    }
}

pub fn to_integer_or_infinity(ctx: &mut Context, v: Value) -> JsResult<f64> {
    let n = to_number(ctx, v)?;
    if n.is_nan() || n == 0.0 {
        Ok(0.0)
    } else {
        Ok(n.trunc())
    }
}

// ---------------------------------------------------------------------------
// Property access
// ---------------------------------------------------------------------------

fn unwrap_primitive_value(o: &Obj) -> Option<Value> {
    o.borrow()
        .props
        .get(&PropKey::from_str("primitiveValue"))
        .map(|p| p.value.clone())
}

pub fn get_prop(ctx: &mut Context, obj: &Obj, key: &PropKey) -> JsResult<Value> {
    let mut cur = Some(obj.clone());
    while let Some(o) = cur {
        // dense array elements take priority for index keys
        if let PropKey::Str(k) = key {
            if let Some(idx) = k.array_index() {
                if let Slots::ArrayElements(dense) = &o.borrow().slots {
                    let d = dense.borrow();
                    if let Some(Some(v)) = d.get(idx as usize) {
                        return Ok(v.clone());
                    }
                    if (idx as usize) < d.len() {
                        return Ok(Value::Undefined); // hole
                    }
                }
            }
        }
        // fast path: plain data property read without cloning accessor Rc's
        if let Some(v) = o.borrow().props.get_value(key) {
            return Ok(v);
        }
        let found = {
            let ob = o.borrow();
            ob.props.get(key).cloned()
        };
        if let Some(p) = found {
            if p.is_accessor() {
                if let Some(getter) = p.get {
                    return ctx.call_value(getter, Value::Object(obj.clone()), vec![]);
                }
                return Ok(Value::Undefined);
            }
            return Ok(p.value.clone());
        }
        cur = o.borrow().prototype.clone();
    }
    Ok(Value::Undefined)
}

/// GetValue for member access on any base (wraps primitives).
pub fn get_value(ctx: &mut Context, base: Value, key: PropKey) -> JsResult<Value> {
    match &base {
        Value::Undefined | Value::Null => Err(ctx.type_error(&format!(
            "Cannot read properties of {} (reading '{}')",
            if matches!(base, Value::Null) {
                "null"
            } else {
                "undefined"
            },
            key.to_js_string().to_string_lossy()
        ))),
        Value::Object(o) => get_prop(ctx, o, &key),
        Value::String(s) => get_string_prop(ctx, s, key),
        _ => {
            let o = to_object(ctx, base)?;
            get_prop(ctx, &o, &key)
        }
    }
}

fn get_string_prop(ctx: &mut Context, s: &JsString, key: PropKey) -> JsResult<Value> {
    // fast paths: length & index
    if let PropKey::Str(k) = &key {
        if k.to_string_lossy() == "length" {
            return Ok(Value::int(s.len() as i64));
        }
        if let Some(i) = k.array_index() {
            if let Some(u) = s.char_at(i as usize) {
                return Ok(Value::String(JsString::from_utf16(vec![u])));
            }
            return Ok(Value::Undefined);
        }
    }
        if let PropKey::Sym(sym) = &key {
            if sym == &ctx.well_known.iterator {
                let f = ctx.make_string_iterator_func();
                return match f {
                    Value::Object(o) => Ok(Value::Object(o)),
                    _ => Err(ctx.type_error("bad string iterator")),
                };
            }
        }
    let o = to_object(ctx, Value::String(s.clone()))?;
    get_prop(ctx, &o, &key)
}

/// Optional-chain member access: undefined for nullish base.
pub fn get_value_opt(ctx: &mut Context, base: Value, key: PropKey) -> JsResult<Value> {
    match base {
        Value::Undefined | Value::Null => Ok(Value::Undefined),
        _ => get_value(ctx, base, key),
    }
}

/// [[Set]] — setter lookup down the chain, else define.
pub fn set_value(ctx: &mut Context, base: Value, key: PropKey, value: Value) -> JsResult<()> {
    let obj = match base {
        Value::Undefined | Value::Null => {
            return Err(ctx.type_error(&format!(
                "Cannot set properties of {} (setting '{}')",
                if matches!(base, Value::Null) {
                    "null"
                } else {
                    "undefined"
                },
                key.to_js_string().to_string_lossy()
            )))
        }
        Value::Object(o) => o,
        _ => to_object(ctx, base)?,
    };
    // 数组索引写入必须落到 dense ArrayElements slot：get_prop 读索引时
    // 优先读 dense，若这里写进 props map 会被 dense 里的旧值遮蔽
    // （典型症状：a=[true]; a[0]++ 后 a[0] 仍是 true）。
    // 同时稀疏赋值（a[4]=3 当 a=[]）需扩展 dense 并同步 length。
    if let PropKey::Str(k) = &key {
        if let Some(idx64) = k.array_index() {
            let idx = idx64 as usize;
            let is_array = matches!(&obj.borrow().slots, Slots::ArrayElements(_));
            if is_array && idx < 100000 {
                let b = obj.borrow();
                if let Slots::ArrayElements(dense) = &b.slots {
                    let need_grow = idx >= dense.borrow().len();
                    // 不可扩展对象不能新增索引属性（Object.preventExtensions/seal/freeze）
                    if need_grow && !b.extensible {
                        drop(b);
                        return Err(ctx.type_error("Cannot add property, object is not extensible"));
                    }
                    {
                        let mut d = dense.borrow_mut();
                        while d.len() <= idx {
                            d.push(None);
                        }
                        d[idx] = Some(value);
                    }
                    drop(b);
                    // 同步 length 属性（array_length 从 props 读）
                    let new_len = {
                        let b = obj.borrow();
                        if let Slots::ArrayElements(dense) = &b.slots {
                            dense.borrow().len()
                        } else {
                            0
                        }
                    };
                    obj.borrow_mut().props.set(
                        PropKey::from_str("length"),
                        Prop::data(Value::int(new_len as i64), true, false, false),
                    );
                    return Ok(());
                }
            }
        }
    }
    // find setter on chain
    let mut cur = Some(obj.clone());
    while let Some(o) = cur {
        let found = o.borrow().props.get(&key).cloned();
        if let Some(p) = found {
            if p.is_accessor() {
                if let Some(setter) = p.set {
                    ctx.call_value(setter, Value::Object(obj.clone()), vec![value])?;
                    return Ok(());
                }
                if !ctx.in_strict() {
                    return Ok(());
                }
                return Err(ctx.type_error(&format!(
                    "Cannot set property '{}' of an object that has only a getter",
                    key.to_js_string().to_string_lossy()
                )));
            }
            if p.writable {
                o.borrow_mut().props.set(key, Prop::data(value, true, p.enumerable, p.configurable));
            } else if ctx.in_strict() {
                return Err(ctx.type_error("Cannot assign to read only property"));
            }
            return Ok(());
        }
        let proto = o.borrow().prototype.clone();
        cur = proto;
    }
    // not found anywhere: create on the base object
    define_value_prop(ctx, &obj, key, value, true, true, true)
}

pub fn define_value_prop(
    _ctx: &mut Context,
    obj: &Obj,
    key: PropKey,
    value: Value,
    writable: bool,
    enumerable: bool,
    configurable: bool,
) -> JsResult<()> {
    obj.borrow_mut()
        .props
        .set(key, Prop::data(value, writable, enumerable, configurable));
    Ok(())
}

pub fn has_prop(ctx: &mut Context, obj: &Obj, key: &PropKey) -> JsResult<bool> {
    let mut cur = Some(obj.clone());
    while let Some(o) = cur {
        if o.borrow().props.contains(key) {
            return Ok(true);
        }
        let p = o.borrow().prototype.clone();
        cur = p;
    }
    // exotic string/number indexing on primitives handled by caller
    let _ = ctx;
    Ok(false)
}

pub fn delete_prop(ctx: &mut Context, obj: &Obj, key: &PropKey) -> JsResult<bool> {
    let found = obj.borrow().props.get(key).cloned();
    if let Some(p) = found {
        if !p.configurable {
            return Err(ctx.type_error(&format!(
                "Cannot delete property '{}'",
                key.to_js_string().to_string_lossy()
            )));
        }
        obj.borrow_mut().props.remove(key);
        return Ok(true);
    }
    Ok(true)
}

/// OrdinaryOwnPropertyKeys: integer keys ascending, then strings, then symbols.
pub fn own_keys(ctx: &mut Context, obj: &Obj) -> JsResult<Vec<PropKey>> {
    // dense array elements surface as enumerable index keys
    if let Slots::ArrayElements(dense) = &obj.borrow().slots {
        let d = dense.borrow();
        let mut idx_keys: Vec<PropKey> = (0..d.len())
            .filter(|i| d[*i].is_some())
            .map(|i| PropKey::Str(JsString::from_str(&i.to_string())))
            .collect();
        drop(d);
        let mut rest = props_own_keys(obj);
        idx_keys.append(&mut rest);
        let _ = ctx;
        return Ok(idx_keys);
    }
    let keys = obj.borrow().props.keys();
    let mut ints: Vec<(u32, PropKey)> = Vec::new();
    let mut strs: Vec<PropKey> = Vec::new();
    let mut syms: Vec<PropKey> = Vec::new();
    for k in keys {
        match &k {
            PropKey::Str(s) => {
                if let Some(i) = s.array_index() {
                    ints.push((i, k.clone()));
                } else {
                    strs.push(k.clone());
                }
            }
            PropKey::Sym(_) => syms.push(k.clone()),
        }
    }
    ints.sort_by_key(|(i, _)| *i);
    let mut out = Vec::with_capacity(ints.len() + strs.len() + syms.len());
    out.extend(ints.into_iter().map(|(_, k)| k));
    out.extend(strs);
    out.extend(syms);
    let _ = ctx;
    Ok(out)
}

/// Enumerable own string keys (Object.keys / for-in own part).
pub fn own_enumerable_string_keys(ctx: &mut Context, obj: &Obj) -> JsResult<Vec<PropKey>> {
    let all = own_keys(ctx, obj)?;
    let dense_len = match &obj.borrow().slots {
        Slots::ArrayElements(d) => d.borrow().len(),
        _ => 0,
    };
    let out: Vec<PropKey> = all
        .into_iter()
        .filter(|k| match k {
            PropKey::Sym(_) => false,
            PropKey::Str(s) => {
                // dense array indices are enumerable
                if let Some(i) = s.array_index() {
                    if (i as usize) < dense_len {
                        return true;
                    }
                }
                let p = obj.borrow().props.get(k).cloned();
                p.map(|p| p.enumerable).unwrap_or(false)
            }
        })
        .collect();
    Ok(out)
}

/// for-in keys: own + inherited enumerable string keys.
pub fn for_in_keys(ctx: &mut Context, obj: &Obj) -> JsResult<Vec<PropKey>> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut cur = Some(obj.clone());
    while let Some(o) = cur {
        for k in own_enumerable_string_keys(ctx, &o)? {
            if seen.insert(k.clone()) {
                out.push(k);
            }
        }
        let p = o.borrow().prototype.clone();
        cur = p;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Method lookup & iterators
// ---------------------------------------------------------------------------

pub fn get_method(ctx: &mut Context, obj: &Obj, key: &PropKey) -> JsResult<Option<Value>> {
    let v = get_prop(ctx, obj, key)?;
    if v.is_nullish() {
        return Ok(None);
    }
    if !v.is_callable() {
        return Err(ctx.type_error("not a function"));
    }
    Ok(Some(v))
}

/// GetIterator (sync or async).
pub fn get_iterator(ctx: &mut Context, obj: Value, is_async: bool) -> JsResult<Obj> {
    let method = match &obj {
        Value::Object(o) => {
            let key = if is_async {
                PropKey::Sym(ctx.well_known.async_iterator.clone())
            } else {
                PropKey::Sym(ctx.well_known.iterator.clone())
            };
            get_method(ctx, o, &key)?
        }
        Value::String(_) => {
            if !is_async {
                return Ok(ctx.string_iterator_for(&obj)?);
            }
            None
        }
        _ => None,
    };
    let f = match method {
        Some(f) => f,
        None => {
            let o = to_object(ctx, obj.clone())?;
            let key = if is_async {
                PropKey::Sym(ctx.well_known.async_iterator.clone())
            } else {
                PropKey::Sym(ctx.well_known.iterator.clone())
            };
            get_method(ctx, &o, &key)?.ok_or_else(|| {
                ctx.type_error(&format!(
                    "{} is not iterable (cannot read property Symbol(Symbol.iterator))",
                    obj.type_of()
                ))
            })?
        }
    };
    let iter = ctx.call_value(f, obj.clone(), vec![])?;
    match iter {
        Value::Object(o) => Ok(o),
        _ => Err(ctx.type_error("Result of the Symbol.iterator method is not an object")),
    }
}

pub fn iterator_next(ctx: &mut Context, iter: &Obj, value: Option<Value>) -> JsResult<Obj> {
    let next = get_method(ctx, iter, &PropKey::from_str("next"))?
        .ok_or_else(|| ctx.type_error("iterator.next is not a function"))?;
    let mut args = Vec::new();
    if let Some(v) = value {
        args.push(v);
    }
    let result = ctx.call_value(next, Value::Object(iter.clone()), args)?;
    match result {
        Value::Object(o) => Ok(o),
        _ => Err(ctx.type_error("Iterator result is not an object")),
    }
}

pub fn iter_result_done(ctx: &mut Context, result: &Obj) -> JsResult<bool> {
    let v = get_prop(ctx, result, &PropKey::from_str("done"))?;
    Ok(v.to_boolean())
}

pub fn iter_result_value(ctx: &mut Context, result: &Obj) -> JsResult<Value> {
    get_prop(ctx, result, &PropKey::from_str("value"))
}

pub fn iterator_close(ctx: &mut Context, iter: &Obj) -> JsResult<()> {
    let ret = match get_method(ctx, iter, &PropKey::from_str("return"))? {
        Some(r) => r,
        None => return Ok(()),
    };
    ctx.call_value(ret, Value::Object(iter.clone()), vec![])?;
    Ok(())
}

pub fn create_iter_result(ctx: &mut Context, value: Value, done: bool) -> Obj {
    let o = Obj::ordinary(Some(ctx.intrinsics.object_proto.clone()), ClassTag::Object);
    o.borrow_mut().props.set(
        PropKey::from_str("value"),
        Prop::data(value, true, true, true),
    );
    o.borrow_mut().props.set(
        PropKey::from_str("done"),
        Prop::data(Value::Bool(done), true, true, true),
    );
    o
}

// ---------------------------------------------------------------------------
// Arithmetic & comparison
// ---------------------------------------------------------------------------

pub fn add(ctx: &mut Context, a: Value, b: Value) -> JsResult<Value> {
    let pa = to_primitive(ctx, a.clone(), "default")?;
    let pb = to_primitive(ctx, b.clone(), "default")?;
    match (&pa, &pb) {
        (Value::String(_), _) | (_, Value::String(_)) => {
            let sa = to_string(ctx, pa)?;
            let sb = to_string(ctx, pb)?;
            Ok(Value::String(sa.concat(&sb)))
        }
        _ => {
            let na = to_number(ctx, pa)?;
            let nb = to_number(ctx, pb)?;
            Ok(Value::Number(na + nb))
        }
    }
}

fn numeric_bin(ctx: &mut Context, a: Value, b: Value, f: impl Fn(f64, f64) -> f64) -> JsResult<Value> {
    let na = to_number(ctx, a)?;
    let nb = to_number(ctx, b)?;
    Ok(Value::Number(f(na, nb)))
}

pub fn sub(ctx: &mut Context, a: Value, b: Value) -> JsResult<Value> {
    numeric_bin(ctx, a, b, |x, y| x - y)
}
pub fn mul(ctx: &mut Context, a: Value, b: Value) -> JsResult<Value> {
    numeric_bin(ctx, a, b, |x, y| x * y)
}
pub fn div(ctx: &mut Context, a: Value, b: Value) -> JsResult<Value> {
    numeric_bin(ctx, a, b, |x, y| x / y)
}
pub fn rem(ctx: &mut Context, a: Value, b: Value) -> JsResult<Value> {
    numeric_bin(ctx, a, b, |x, y| x % y)
}
pub fn pow(ctx: &mut Context, a: Value, b: Value) -> JsResult<Value> {
    numeric_bin(ctx, a, b, |x, y| x.powf(y))
}

pub fn bit_and(ctx: &mut Context, a: Value, b: Value) -> JsResult<Value> {
    numeric_bin(ctx, a, b, |x, y| {
        (crate::builtins::number::to_int32(x) & crate::builtins::number::to_int32(y)) as f64
    })
}
pub fn bit_or(ctx: &mut Context, a: Value, b: Value) -> JsResult<Value> {
    numeric_bin(ctx, a, b, |x, y| {
        (crate::builtins::number::to_int32(x) as u32 | crate::builtins::number::to_int32(y) as u32) as f64
    })
}
pub fn bit_xor(ctx: &mut Context, a: Value, b: Value) -> JsResult<Value> {
    numeric_bin(ctx, a, b, |x, y| {
        (crate::builtins::number::to_int32(x) as u32 ^ crate::builtins::number::to_int32(y) as u32) as f64
    })
}
pub fn shl(ctx: &mut Context, a: Value, b: Value) -> JsResult<Value> {
    numeric_bin(ctx, a, b, |x, y| {
        (crate::builtins::number::to_int32(x) << (crate::builtins::number::to_uint32(y) & 31)) as f64
    })
}
pub fn shr(ctx: &mut Context, a: Value, b: Value) -> JsResult<Value> {
    numeric_bin(ctx, a, b, |x, y| {
        (crate::builtins::number::to_int32(x) >> (crate::builtins::number::to_uint32(y) & 31)) as f64
    })
}
pub fn ushr(ctx: &mut Context, a: Value, b: Value) -> JsResult<Value> {
    numeric_bin(ctx, a, b, |x, y| {
        (crate::builtins::number::to_uint32(x) >> (crate::builtins::number::to_uint32(y) & 31)) as f64
    })
}

/// Abstract equality (==).
pub fn abstract_equals(ctx: &mut Context, a: Value, b: Value) -> JsResult<bool> {
    match (&a, &b) {
        // 数字相等直接用 `==`：NaN 与任何值（含自身）都不等，符合 JS 语义。
        // 旧代码 `x == y || (x.is_nan() || y.is_nan()) == false` 因运算符优先级
        // 变成 `x == y || !(NaN)`，非 NaN 时恒为 true，导致 3 == 1 也返回 true。
        (Value::Number(x), Value::Number(y)) => Ok(x == y),
        (Value::String(x), Value::String(y)) => Ok(x.strict_equals(y)),
        (Value::Bool(x), _) => abstract_equals(ctx, Value::Number(if *x { 1.0 } else { 0.0 }), b),
        (_, Value::Bool(y)) => abstract_equals(ctx, a, Value::Number(if *y { 1.0 } else { 0.0 })),
        (Value::Number(_), Value::String(_)) => {
            let y = to_number(ctx, b)?;
            Ok(a.as_number().unwrap() == y)
        }
        (Value::String(_), Value::Number(_)) => {
            let x = to_number(ctx, a)?;
            Ok(x == b.as_number().unwrap())
        }
        (Value::Symbol(_), _) | (_, Value::Symbol(_)) => Ok(false),
        (Value::Object(_), Value::Object(_)) => Ok(a.strict_equals(&b)),
        (Value::Object(_), Value::Undefined | Value::Null) => Ok(false),
        (Value::Undefined | Value::Null, Value::Object(_)) => Ok(false),
        // null 与 undefined 互相宽松相等（JS: null == undefined 为 true）
        (Value::Undefined | Value::Null, Value::Undefined | Value::Null) => Ok(true),
        (Value::Undefined | Value::Null, _) | (_, Value::Undefined | Value::Null) => Ok(false),
        (Value::Object(_), _) => {
            let p = to_primitive(ctx, a, "default")?;
            abstract_equals(ctx, p, b)
        }
        (_, Value::Object(_)) => {
            let p = to_primitive(ctx, b, "default")?;
            abstract_equals(ctx, a, p)
        }
    }
}

fn compare_nums(x: f64, y: f64, op: &str) -> bool {
    if x.is_nan() || y.is_nan() {
        return false;
    }
    match op {
        "<" => x < y,
        ">" => x > y,
        "<=" => x <= y,
        ">=" => x >= y,
        _ => false,
    }
}

pub fn compare(ctx: &mut Context, a: Value, b: Value, op: &str) -> JsResult<bool> {
    let pa = to_primitive(ctx, a, "number")?;
    let pb = to_primitive(ctx, b, "number")?;
    match (&pa, &pb) {
        (Value::String(x), Value::String(y)) => {
            // lexicographic by UTF-16 code units
            let xu = x.units();
            let yu = y.units();
            let ord = match op {
                "<" => xu < yu,
                ">" => xu > yu,
                "<=" => xu <= yu,
                ">=" => xu >= yu,
                _ => false,
            };
            Ok(ord)
        }
        _ => {
            let x = to_number(ctx, pa)?;
            let y = to_number(ctx, pb)?;
            Ok(compare_nums(x, y, op))
        }
    }
}

pub fn instance_of(ctx: &mut Context, v: Value, ctor: Value) -> JsResult<bool> {
    let c = match &ctor {
        Value::Object(o) => o.clone(),
        _ => return Err(ctx.type_error("Right-hand side of 'instanceof' is not an object")),
    };
    // Symbol.hasInstance
    let h = get_method(ctx, &c, &PropKey::Sym(ctx.well_known.has_instance.clone()))?;
    if let Some(f) = h {
        let r = ctx.call_value(f, ctor.clone(), vec![v])?;
        return Ok(r.to_boolean());
    }
    if c.borrow().class != ClassTag::Function {
        return Err(ctx.type_error("Right-hand side of 'instanceof' is not callable"));
    }
    let mut proto = match v {
        Value::Object(o) => o.borrow().prototype.clone(),
        _ => None,
    };
    let ctor_proto = get_prop(ctx, &c, &PropKey::from_str("prototype"))?;
    let ctor_proto = match ctor_proto {
        Value::Object(p) => p,
        _ => return Err(ctx.type_error("Function has non-object prototype in instanceof check")),
    };
    while let Some(p) = proto {
        if p.ptr_eq(&ctor_proto) {
            return Ok(true);
        }
        let next = p.borrow().prototype.clone();
        proto = next;
    }
    Ok(false)
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

pub fn create_error(ctx: &mut Context, kind: &str, msg: &str) -> Value {
    let ctor = ctx
        .get_error_ctor(kind)
        .unwrap_or_else(|| ctx.intrinsics.error_ctor.clone());
    let proto = get_prop(ctx, &ctor, &PropKey::from_str("prototype"))
        .ok()
        .and_then(|v| v.as_object())
        .unwrap_or_else(|| ctx.intrinsics.error_proto.clone());
    let obj = Obj::ordinary(Some(proto), ClassTag::Error);
    if !msg.is_empty() {
        obj.borrow_mut().props.set(
            PropKey::from_str("message"),
            Prop::data(Value::str(msg), true, false, true),
        );
    }
    obj.borrow_mut().props.set(
        PropKey::from_str("name"),
        Prop::data(Value::str(kind), true, false, true),
    );
    Value::Object(obj)
}

fn props_own_keys(obj: &Obj) -> Vec<PropKey> {
    obj.borrow().props.keys()
}
