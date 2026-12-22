//! Array builtin (js_array.c equivalent) + dense element access helpers.

use crate::error::JsResult;
use crate::realm::Context;
use crate::value::*;
use std::cell::RefCell;
use std::rc::Rc;

/// Dense element view (props fallback for sparse indices).
pub fn dense_elements(ctx: &mut Context, arr: &Obj) -> Vec<Value> {
    let mut out = Vec::new();
    if let Slots::ArrayElements(dense) = &arr.borrow().slots {
        for e in dense.borrow().iter() {
            if let Some(v) = e {
                out.push(v.clone());
            } else {
                out.push(Value::Undefined);
            }
        }
        return out;
    }
    let len = array_length(ctx, arr) as usize;
    for i in 0..len {
        let _ = ctx;
        let v = arr
            .borrow()
            .props
            .get(&PropKey::Str(JsString::from_str(&i.to_string())))
            .map(|p| p.value.clone())
            .unwrap_or(Value::Undefined);
        out.push(v);
    }
    out
}

pub fn array_length(ctx: &mut Context, arr: &Obj) -> f64 {
    let v = crate::ops::get_prop(ctx, arr, &PropKey::from_str("length")).unwrap_or(Value::int(0));
    v.as_number().unwrap_or(0.0)
}

pub fn make_array(ctx: &Context, items: Vec<Value>) -> Value {
    Value::Object(ctx.new_array(items))
}

/// Public push helper for builtin modules.
pub fn array_push_pub(ctx: &mut Context, arr: &Obj, v: Value) {
    let mut len = array_length(ctx, arr) as usize;
    set_elem(ctx, arr, len, v).unwrap_or(());
    len += 1;
    arr.borrow_mut().props.set(
        PropKey::from_str("length"),
        Prop::data(Value::int(len as i64), true, false, false),
    );
}

fn this_array(ctx: &mut Context, this: &Value) -> JsResult<Obj> {
    match this {
        Value::Object(o) if o.borrow().class == ClassTag::Array => Ok(o.clone()),
        Value::Object(_) => {
            let o = this.as_object().expect("object");
            Ok(o)
        }
        _ => Err(ctx.type_error("Array method called on non-object")),
    }
}

/// Get element i (dense or prop).
fn get_elem(ctx: &mut Context, arr: &Obj, i: usize) -> JsResult<Value> {
    if let Slots::ArrayElements(dense) = &arr.borrow().slots {
        if let Some(Some(v)) = dense.borrow().get(i) {
            return Ok(v.clone());
        }
        if i < dense.borrow().len() {
            return Ok(Value::Undefined);
        }
    }
    crate::ops::get_value(ctx, Value::Object(arr.clone()), PropKey::Str(JsString::from_str(&i.to_string())))
}

fn set_elem(ctx: &mut Context, arr: &Obj, i: usize, v: Value) -> JsResult<()> {
    {
        let b = arr.borrow();
        if let Slots::ArrayElements(dense) = &b.slots {
            let mut d = dense.borrow_mut();
            if i < d.len() {
                d[i] = Some(v);
                return Ok(());
            }
            if i < 100000 {
                while d.len() < i {
                    d.push(None);
                }
                d.push(Some(v));
                return Ok(());
            }
        }
    }
    crate::ops::set_value(
        ctx,
        Value::Object(arr.clone()),
        PropKey::Str(JsString::from_str(&i.to_string())),
        v,
    )
}

fn is_callback(v: &Value) -> bool {
    v.is_callable()
}

pub fn install(ctx: &mut Context) {
    let proto = ctx.intrinsics.array_proto.clone();
    let ctor = ctx.intrinsics.array_ctor.clone();

    // constructor
    ctor.borrow_mut().slots = Slots::Function(FunctionData {
        name: JsString::from_str("Array"),
        length: 1,
        kind: FunctionKind::Native(Rc::new(
            |ctx: &mut Context, _this: Value, args: Vec<Value>| {
                if args.len() == 1 {
                    if let Value::Number(n) = args[0] {
                        if n.fract() != 0.0 || n > 4294967295.0 || n < 0.0 {
                            return Err(ctx.range_error("Invalid array length"));
                        }
                        let arr = ctx.new_array(Vec::new());
                        arr.borrow_mut().props.set(
                            PropKey::from_str("length"),
                            Prop::data(Value::Number(n), true, false, false),
                        );
                        return Ok(Value::Object(arr));
                    }
                }
                Ok(make_array(ctx, args))
            },
        )),
    });
    ctor.borrow_mut().props.set(
        PropKey::from_str("prototype"),
        Prop::data(Value::Object(proto.clone()), false, false, false),
    );

    // Array.isArray
    let is_array_fn = ctx.new_native_fn("isArray", 1, Rc::new(
        |_ctx: &mut Context, _this: Value, args: Vec<Value>| {
            Ok(Value::Bool(matches!(
                args.first(),
                Some(Value::Object(o)) if o.borrow().class == ClassTag::Array
            )))
        },
    ));
    ctor.borrow_mut().props.set(
        PropKey::from_str("isArray"),
        Prop::data(is_array_fn, true, false, true),
    );

    // Array.from
    let from_fn = ctx.new_native_fn("from", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let src = args.first().cloned().unwrap_or(Value::Undefined);
            let map_fn = args.get(1).cloned().filter(is_callback);
            let mut items = Vec::new();
            if let Value::Object(o) = &src {
                if o.borrow().class == ClassTag::Array {
                    for v in dense_elements(ctx, o) {
                        items.push(v);
                    }
                } else {
                    let len_v = crate::ops::get_prop(ctx, o, &PropKey::from_str("length"))?;
                    if let Some(n) = len_v.as_number() {
                        // array-like
                        for i in 0..(n.max(0.0) as usize) {
                            items.push(crate::ops::get_prop(
                                ctx,
                                o,
                                &PropKey::Str(JsString::from_str(&i.to_string())),
                            )?);
                        }
                    } else {
                        let iter = crate::ops::get_iterator(ctx, src.clone(), false)?;
                        loop {
                            let r = crate::ops::iterator_next(ctx, &iter, None)?;
                            if crate::ops::iter_result_done(ctx, &r)? {
                                break;
                            }
                            items.push(crate::ops::iter_result_value(ctx, &r)?);
                        }
                    }
                }
            } else if let Value::String(s) = &src {
                for ch in string_code_points(s) {
                    items.push(Value::String(JsString::from_utf16(
                        ch.encode_utf16(&mut [0u16; 2]).to_vec(),
                    )));
                }
            } else if !src.is_nullish() {
                let iter = crate::ops::get_iterator(ctx, src.clone(), false)?;
                loop {
                    let r = crate::ops::iterator_next(ctx, &iter, None)?;
                    if crate::ops::iter_result_done(ctx, &r)? {
                        break;
                    }
                    items.push(crate::ops::iter_result_value(ctx, &r)?);
                }
            }
            if let Some(f) = map_fn {
                for (i, v) in items.iter_mut().enumerate() {
                    let r = ctx.call_value(
                        f.clone(),
                        Value::Undefined,
                        vec![v.clone(), Value::int(i as i64)],
                    )?;
                    *v = r;
                }
            }
            Ok(make_array(ctx, items))
        },
    ));
    ctor.borrow_mut().props.set(
        PropKey::from_str("from"),
        Prop::data(from_fn, true, false, true),
    );

    // Array.of
    let of_fn = ctx.new_native_fn("of", 0, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| Ok(make_array(ctx, args)),
    ));
    ctor.borrow_mut().props.set(
        PropKey::from_str("of"),
        Prop::data(of_fn, true, false, true),
    );

    // ---- prototype methods ----

    // push
    let push_fn = ctx.new_native_fn("push", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let mut len = array_length(ctx, &arr) as usize;
            for a in args {
                set_elem(ctx, &arr, len, a)?;
                len += 1;
            }
            arr.borrow_mut().props.set(
                PropKey::from_str("length"),
                Prop::data(Value::int(len as i64), true, false, false),
            );
            Ok(Value::int(len as i64))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("push"),
        Prop::data(push_fn, true, false, true),
    );

    // pop
    let pop_fn = ctx.new_native_fn("pop", 0, Rc::new(
        |ctx: &mut Context, this: Value, _args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let len = array_length(ctx, &arr);
            if len == 0.0 {
                return Ok(Value::Undefined);
            }
            let last = get_elem(ctx, &arr, len as usize - 1)?;
            arr.borrow_mut().props.set(
                PropKey::from_str("length"),
                Prop::data(Value::int(len as i64 - 1), true, false, false),
            );
            Ok(last)
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("pop"),
        Prop::data(pop_fn, true, false, true),
    );

    // shift
    let shift_fn = ctx.new_native_fn("shift", 0, Rc::new(
        |ctx: &mut Context, this: Value, _args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let len = array_length(ctx, &arr) as usize;
            if len == 0 {
                return Ok(Value::Undefined);
            }
            let first = get_elem(ctx, &arr, 0)?;
            let n = len - 1;
            for i in 0..n {
                let v = get_elem(ctx, &arr, i + 1)?;
                set_elem(ctx, &arr, i, v)?;
            }
            arr.borrow_mut().props.set(
                PropKey::from_str("length"),
                Prop::data(Value::int(n as i64), true, false, false),
            );
            Ok(first)
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("shift"),
        Prop::data(shift_fn, true, false, true),
    );

    // unshift
    let unshift_fn = ctx.new_native_fn("unshift", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let old_len = array_length(ctx, &arr) as usize;
            let n = args.len();
            let new_len = old_len + n;
            for i in (0..old_len).rev() {
                let v = get_elem(ctx, &arr, i)?;
                set_elem(ctx, &arr, i + n, v)?;
            }
            for (i, a) in args.iter().enumerate() {
                set_elem(ctx, &arr, i, a.clone())?;
            }
            arr.borrow_mut().props.set(
                PropKey::from_str("length"),
                Prop::data(Value::int(new_len as i64), true, false, false),
            );
            Ok(Value::int(new_len as i64))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("unshift"),
        Prop::data(unshift_fn, true, false, true),
    );

    // join
    let join_fn = ctx.new_native_fn("join", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let sep = match args.first() {
                Some(Value::Undefined) | None => ",".to_string(),
                Some(v) => crate::ops::to_string(ctx, v.clone())?.to_string_lossy(),
            };
            let len = array_length(ctx, &arr) as usize;
            let mut parts = Vec::new();
            for i in 0..len {
                let v = get_elem(ctx, &arr, i)?;
                if v.is_nullish() {
                    parts.push(String::new());
                } else {
                    parts.push(crate::ops::to_string(ctx, v)?.to_string_lossy());
                }
            }
            Ok(Value::str(&parts.join(&sep)))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("join"),
        Prop::data(join_fn, true, false, true),
    );

    // slice
    let slice_fn = ctx.new_native_fn("slice", 2, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let len = array_length(ctx, &arr) as f64;
            let start = slice_index(args.first(), len, 0.0);
            let end = slice_index(args.get(1), len, len);
            let mut items = Vec::new();
            let mut i = start as usize;
            while i < end as usize {
                items.push(get_elem(ctx, &arr, i)?);
                i += 1;
            }
            Ok(make_array(ctx, items))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("slice"),
        Prop::data(slice_fn, true, false, true),
    );

    // indexOf / lastIndexOf / includes
    let index_of = ctx.new_native_fn("indexOf", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let target = args.first().cloned().unwrap_or(Value::Undefined);
            let len = array_length(ctx, &arr) as f64;
            let start = match args.get(1) {
                Some(v) => crate::ops::to_integer_or_infinity(ctx, v.clone())?,
                None => 0.0,
            };
            let from = if start < 0.0 {
                ((len + start).max(0.0)) as usize
            } else {
                (start.min(len)) as usize
            };
            for i in from..(len as usize) {
                let v = get_elem(ctx, &arr, i)?;
                if v.strict_equals(&target) {
                    return Ok(Value::int(i as i64));
                }
            }
            Ok(Value::int(-1))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("indexOf"),
        Prop::data(index_of, true, false, true),
    );

    let last_index_of = ctx.new_native_fn("lastIndexOf", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let target = args.first().cloned().unwrap_or(Value::Undefined);
            let len = array_length(ctx, &arr) as usize;
            for i in (0..len).rev() {
                let v = get_elem(ctx, &arr, i)?;
                if v.strict_equals(&target) {
                    return Ok(Value::int(i as i64));
                }
            }
            Ok(Value::int(-1))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("lastIndexOf"),
        Prop::data(last_index_of, true, false, true),
    );

    let includes_fn = ctx.new_native_fn("includes", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let target = args.first().cloned().unwrap_or(Value::Undefined);
            let len = array_length(ctx, &arr) as usize;
            for i in 0..len {
                let v = get_elem(ctx, &arr, i)?;
                if v.same_value_zero(&target) {
                    return Ok(Value::Bool(true));
                }
            }
            Ok(Value::Bool(false))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("includes"),
        Prop::data(includes_fn, true, false, true),
    );

    // concat
    let concat_fn = ctx.new_native_fn("concat", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let mut items = dense_elements(ctx, &arr);
            for a in args {
                match a {
                    Value::Object(o) if o.borrow().class == ClassTag::Array => {
                        items.extend(dense_elements(ctx, &o));
                    }
                    other => items.push(other),
                }
            }
            Ok(make_array(ctx, items))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("concat"),
        Prop::data(concat_fn, true, false, true),
    );

    // reverse
    let reverse_fn = ctx.new_native_fn("reverse", 0, Rc::new(
        |ctx: &mut Context, this: Value, _args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let len = array_length(ctx, &arr) as usize;
            for i in 0..len / 2 {
                let a = get_elem(ctx, &arr, i)?;
                let b = get_elem(ctx, &arr, len - 1 - i)?;
                set_elem(ctx, &arr, i, b)?;
                set_elem(ctx, &arr, len - 1 - i, a)?;
            }
            Ok(Value::Object(arr))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("reverse"),
        Prop::data(reverse_fn, true, false, true),
    );

    // forEach / map / filter / find / findIndex / findLast / findLastIndex / some / every
    let foreach_fn = ctx.new_native_fn("forEach", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let f = match args.first() {
                Some(v) if v.is_callable() => v.clone(),
                _ => return Err(ctx.type_error("undefined is not a function")),
            };
            let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
            let len = array_length(ctx, &arr) as usize;
            for i in 0..len {
                let v = get_elem(ctx, &arr, i)?;
                ctx.call_value(
                    f.clone(),
                    this_arg.clone(),
                    vec![v, Value::int(i as i64), Value::Object(arr.clone())],
                )?;
            }
            Ok(Value::Undefined)
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("forEach"),
        Prop::data(foreach_fn, true, false, true),
    );

    let map_fn = ctx.new_native_fn("map", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let f = match args.first() {
                Some(v) if v.is_callable() => v.clone(),
                _ => return Err(ctx.type_error("undefined is not a function")),
            };
            let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
            let len = array_length(ctx, &arr) as usize;
            let mut out = Vec::with_capacity(len);
            for i in 0..len {
                let v = get_elem(ctx, &arr, i)?;
                let r = ctx.call_value(
                    f.clone(),
                    this_arg.clone(),
                    vec![v, Value::int(i as i64), Value::Object(arr.clone())],
                )?;
                out.push(r);
            }
            Ok(make_array(ctx, out))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("map"),
        Prop::data(map_fn, true, false, true),
    );

    let filter_fn = ctx.new_native_fn("filter", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let f = match args.first() {
                Some(v) if v.is_callable() => v.clone(),
                _ => return Err(ctx.type_error("undefined is not a function")),
            };
            let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
            let len = array_length(ctx, &arr) as usize;
            let mut out = Vec::new();
            for i in 0..len {
                let v = get_elem(ctx, &arr, i)?;
                let keep = ctx.call_value(
                    f.clone(),
                    this_arg.clone(),
                    vec![v.clone(), Value::int(i as i64), Value::Object(arr.clone())],
                )?;
                if keep.to_boolean() {
                    out.push(v);
                }
            }
            Ok(make_array(ctx, out))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("filter"),
        Prop::data(filter_fn, true, false, true),
    );

    let find_fn = ctx.new_native_fn("find", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let f = match args.first() {
                Some(v) if v.is_callable() => v.clone(),
                _ => return Err(ctx.type_error("undefined is not a function")),
            };
            let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
            let len = array_length(ctx, &arr) as usize;
            for i in 0..len {
                let v = get_elem(ctx, &arr, i)?;
                let hit = ctx.call_value(
                    f.clone(),
                    this_arg.clone(),
                    vec![v.clone(), Value::int(i as i64), Value::Object(arr.clone())],
                )?;
                if hit.to_boolean() {
                    return Ok(v);
                }
            }
            Ok(Value::Undefined)
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("find"),
        Prop::data(find_fn, true, false, true),
    );

    let find_index_fn = ctx.new_native_fn("findIndex", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let f = match args.first() {
                Some(v) if v.is_callable() => v.clone(),
                _ => return Err(ctx.type_error("undefined is not a function")),
            };
            let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
            let len = array_length(ctx, &arr) as usize;
            for i in 0..len {
                let v = get_elem(ctx, &arr, i)?;
                let hit = ctx.call_value(
                    f.clone(),
                    this_arg.clone(),
                    vec![v, Value::int(i as i64), Value::Object(arr.clone())],
                )?;
                if hit.to_boolean() {
                    return Ok(Value::int(i as i64));
                }
            }
            Ok(Value::int(-1))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("findIndex"),
        Prop::data(find_index_fn, true, false, true),
    );

    let some_fn = ctx.new_native_fn("some", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let f = match args.first() {
                Some(v) if v.is_callable() => v.clone(),
                _ => return Err(ctx.type_error("undefined is not a function")),
            };
            let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
            let len = array_length(ctx, &arr) as usize;
            for i in 0..len {
                let v = get_elem(ctx, &arr, i)?;
                let r = ctx.call_value(
                    f.clone(),
                    this_arg.clone(),
                    vec![v, Value::int(i as i64), Value::Object(arr.clone())],
                )?;
                if r.to_boolean() {
                    return Ok(Value::Bool(true));
                }
            }
            Ok(Value::Bool(false))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("some"),
        Prop::data(some_fn, true, false, true),
    );

    let every_fn = ctx.new_native_fn("every", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let f = match args.first() {
                Some(v) if v.is_callable() => v.clone(),
                _ => return Err(ctx.type_error("undefined is not a function")),
            };
            let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
            let len = array_length(ctx, &arr) as usize;
            for i in 0..len {
                let v = get_elem(ctx, &arr, i)?;
                let r = ctx.call_value(
                    f.clone(),
                    this_arg.clone(),
                    vec![v, Value::int(i as i64), Value::Object(arr.clone())],
                )?;
                if !r.to_boolean() {
                    return Ok(Value::Bool(false));
                }
            }
            Ok(Value::Bool(true))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("every"),
        Prop::data(every_fn, true, false, true),
    );

    // reduce / reduceRight
    let reduce_fn = ctx.new_native_fn("reduce", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let f = match args.first() {
                Some(v) if v.is_callable() => v.clone(),
                _ => return Err(ctx.type_error("undefined is not a function")),
            };
            let len = array_length(ctx, &arr) as usize;
            let mut acc;
            let mut start = 0usize;
            match args.get(1) {
                Some(init) => {
                    acc = init.clone();
                }
                None => {
                    if len == 0 {
                        return Err(ctx.type_error("Reduce of empty array with no initial value"));
                    }
                    acc = get_elem(ctx, &arr, 0)?;
                    start = 1;
                }
            }
            for i in start..len {
                let v = get_elem(ctx, &arr, i)?;
                acc = ctx.call_value(
                    f.clone(),
                    Value::Undefined,
                    vec![acc, v, Value::int(i as i64), Value::Object(arr.clone())],
                )?;
            }
            Ok(acc)
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("reduce"),
        Prop::data(reduce_fn, true, false, true),
    );

    let reduce_right_fn = ctx.new_native_fn("reduceRight", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let f = match args.first() {
                Some(v) if v.is_callable() => v.clone(),
                _ => return Err(ctx.type_error("undefined is not a function")),
            };
            let len = array_length(ctx, &arr) as usize;
            let mut acc;
            let mut start = len.saturating_sub(1);
            match args.get(1) {
                Some(init) => {
                    acc = init.clone();
                }
                None => {
                    if len == 0 {
                        return Err(ctx.type_error("Reduce of empty array with no initial value"));
                    }
                    acc = get_elem(ctx, &arr, len - 1)?;
                    start = len.saturating_sub(2);
                }
            }
            for i in (0..=start).rev() {
                let v = get_elem(ctx, &arr, i)?;
                acc = ctx.call_value(
                    f.clone(),
                    Value::Undefined,
                    vec![acc, v, Value::int(i as i64), Value::Object(arr.clone())],
                )?;
            }
            Ok(acc)
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("reduceRight"),
        Prop::data(reduce_right_fn, true, false, true),
    );

    // sort
    let sort_fn = ctx.new_native_fn("sort", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let f = args.first().cloned().filter(is_callback);
            let len = array_length(ctx, &arr) as usize;
            let mut items = Vec::with_capacity(len);
            for i in 0..len {
                items.push(get_elem(ctx, &arr, i)?);
            }
            // move undefineds to the end per spec
            let mut defined: Vec<Value> = Vec::new();
            let undef_count = items.iter().filter(|v| v.is_undefined()).count();
            for v in items {
                if !v.is_undefined() {
                    defined.push(v);
                }
            }
            sort_values(ctx, &mut defined, f)?;
            for _ in 0..undef_count {
                defined.push(Value::Undefined);
            }
            for (i, v) in defined.into_iter().enumerate() {
                set_elem(ctx, &arr, i, v)?;
            }
            Ok(Value::Object(arr))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("sort"),
        Prop::data(sort_fn, true, false, true),
    );

    // splice
    let splice_fn = ctx.new_native_fn("splice", 2, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let len = array_length(ctx, &arr) as f64;
            let start = slice_index(args.first(), len, 0.0).max(0.0).min(len) as usize;
            let delete_count = match args.get(1) {
                Some(v) => crate::ops::to_integer_or_infinity(ctx, v.clone())?
                    .max(0.0)
                    .min(len - start as f64) as usize,
                None => len as usize - start,
            };
            let inserted: Vec<Value> = args.iter().skip(2).cloned().collect();
            let mut removed = Vec::new();
            for i in 0..delete_count {
                removed.push(get_elem(ctx, &arr, start + i)?);
            }
            let tail: Vec<Value> = ((start + delete_count)..len as usize)
                .map(|i| get_elem(ctx, &arr, i))
                .collect::<JsResult<Vec<_>>>()?;
            let mut pos = start;
            for v in &inserted {
                set_elem(ctx, &arr, pos, v.clone())?;
                pos += 1;
            }
            for v in &tail {
                set_elem(ctx, &arr, pos, v.clone())?;
                pos += 1;
            }
            let new_len = start + inserted.len() + tail.len();
            arr.borrow_mut().props.set(
                PropKey::from_str("length"),
                Prop::data(Value::int(new_len as i64), true, false, false),
            );
            Ok(make_array(ctx, removed))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("splice"),
        Prop::data(splice_fn, true, false, true),
    );

    // fill
    let fill_fn = ctx.new_native_fn("fill", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let v = args.first().cloned().unwrap_or(Value::Undefined);
            let len = array_length(ctx, &arr) as f64;
            let start = slice_index(args.get(1), len, 0.0).max(0.0) as usize;
            let end = slice_index(args.get(2), len, len).max(0.0) as usize;
            for i in start..end.min(len as usize) {
                set_elem(ctx, &arr, i, v.clone())?;
            }
            Ok(Value::Object(arr))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("fill"),
        Prop::data(fill_fn, true, false, true),
    );

    // flat / flatMap
    let flat_fn = ctx.new_native_fn("flat", 0, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let depth = match args.first() {
                Some(v) => crate::ops::to_integer_or_infinity(ctx, v.clone())?,
                None => 1.0,
            };
            let mut out = Vec::new();
            fn flatten(ctx: &mut Context, arr: &Obj, depth: f64, out: &mut Vec<Value>) -> JsResult<()> {
                let len = array_length(ctx, arr) as usize;
                for i in 0..len {
                    let v = get_elem(ctx, arr, i)?;
                    if let Value::Object(o) = &v {
                        if o.borrow().class == ClassTag::Array && depth >= 1.0 {
                            flatten(ctx, o, depth - 1.0, out)?;
                            continue;
                        }
                    }
                    if !v.is_undefined() {
                        out.push(v);
                    }
                }
                Ok(())
            }
            flatten(ctx, &arr, depth, &mut out)?;
            Ok(make_array(ctx, out))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("flat"),
        Prop::data(flat_fn, true, false, true),
    );

    let flat_map_fn = ctx.new_native_fn("flatMap", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let f = match args.first() {
                Some(v) if v.is_callable() => v.clone(),
                _ => return Err(ctx.type_error("undefined is not a function")),
            };
            let len = array_length(ctx, &arr) as usize;
            let mut out = Vec::new();
            for i in 0..len {
                let v = get_elem(ctx, &arr, i)?;
                let r = ctx.call_value(
                    f.clone(),
                    Value::Undefined,
                    vec![v, Value::int(i as i64), Value::Object(arr.clone())],
                )?;
                if let Value::Object(o) = &r {
                    if o.borrow().class == ClassTag::Array {
                        out.extend(dense_elements(ctx, o));
                        continue;
                    }
                }
                out.push(r);
            }
            Ok(make_array(ctx, out))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("flatMap"),
        Prop::data(flat_map_fn, true, false, true),
    );

    // findLast / findLastIndex
    let find_last_fn = ctx.new_native_fn("findLast", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let f = match args.first() {
                Some(v) if v.is_callable() => v.clone(),
                _ => return Err(ctx.type_error("undefined is not a function")),
            };
            let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
            let len = array_length(ctx, &arr) as usize;
            for i in (0..len).rev() {
                let v = get_elem(ctx, &arr, i)?;
                let hit = ctx.call_value(
                    f.clone(),
                    this_arg.clone(),
                    vec![v.clone(), Value::int(i as i64), Value::Object(arr.clone())],
                )?;
                if hit.to_boolean() {
                    return Ok(v);
                }
            }
            Ok(Value::Undefined)
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("findLast"),
        Prop::data(find_last_fn, true, false, true),
    );

    let find_last_index_fn = ctx.new_native_fn("findLastIndex", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let f = match args.first() {
                Some(v) if v.is_callable() => v.clone(),
                _ => return Err(ctx.type_error("undefined is not a function")),
            };
            let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
            let len = array_length(ctx, &arr) as usize;
            for i in (0..len).rev() {
                let v = get_elem(ctx, &arr, i)?;
                let hit = ctx.call_value(
                    f.clone(),
                    this_arg.clone(),
                    vec![v, Value::int(i as i64), Value::Object(arr.clone())],
                )?;
                if hit.to_boolean() {
                    return Ok(Value::int(i as i64));
                }
            }
            Ok(Value::int(-1))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("findLastIndex"),
        Prop::data(find_last_index_fn, true, false, true),
    );

    // at
    let at_fn = ctx.new_native_fn("at", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            let len = array_length(ctx, &arr) as i64;
            let idx = match args.first() {
                Some(v) => crate::ops::to_integer_or_infinity(ctx, v.clone())? as i64,
                None => return Ok(Value::Undefined),
            };
            let real = if idx < 0 { len + idx } else { idx };
            if real < 0 || real >= len {
                return Ok(Value::Undefined);
            }
            get_elem(ctx, &arr, real as usize)
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("at"),
        Prop::data(at_fn, true, false, true),
    );

    // keys / values / entries / [Symbol.iterator]
    let keys_iter = ctx.new_native_fn("keys", 0, Rc::new(
        |ctx: &mut Context, this: Value, _args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            Ok(Value::Object(crate::builtins::array::array_iterator_for(ctx, &arr, ArrayIterKind::Keys)))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("keys"),
        Prop::data(keys_iter, true, false, true),
    );
    let values_iter = ctx.new_native_fn("values", 0, Rc::new(
        |ctx: &mut Context, this: Value, _args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            Ok(Value::Object(crate::builtins::array::array_iterator_for(ctx, &arr, ArrayIterKind::Values)))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("values"),
        Prop::data(values_iter, true, false, true),
    );
    let entries_iter = ctx.new_native_fn("entries", 0, Rc::new(
        |ctx: &mut Context, this: Value, _args: Vec<Value>| {
            let arr = this_array(ctx, &this)?;
            Ok(Value::Object(crate::builtins::array::array_iterator_for(ctx, &arr, ArrayIterKind::Entries)))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("entries"),
        Prop::data(entries_iter, true, false, true),
    );
    let sym_iter = ctx.well_known.iterator.clone();
    proto.borrow_mut().props.set(
        PropKey::Sym(sym_iter),
        Prop::data(
            ctx.new_native_fn("[Symbol.iterator]", 0, Rc::new(
                |ctx: &mut Context, this: Value, _args: Vec<Value>| {
                    let arr = this_array(ctx, &this)?;
                    Ok(Value::Object(crate::builtins::array::array_iterator_for(ctx, &arr, ArrayIterKind::Values)))
                },
            )),
            true,
            true,
            true,
        ),
    );

    // toString → join
    let tostr = ctx.new_native_fn("toString", 0, Rc::new(
        |ctx: &mut Context, this: Value, _args: Vec<Value>| {
            let join = crate::ops::get_prop(
                ctx,
                &this.as_object().unwrap_or_else(|| ctx.new_object()),
                &PropKey::from_str("join"),
            )?;
            ctx.call_value(join, this, vec![])
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("toString"),
        Prop::data(tostr, true, false, true),
    );
}

#[derive(Clone, Copy)]
pub enum ArrayIterKind {
    Keys,
    Values,
    Entries,
}

/// 惰性数组迭代器 next：每次按需读取目标 length 与当前元素。
/// 返回 (value, done)。供 native next 与 VM fast path 共用。
pub fn lazy_array_iter_next(
    ctx: &mut Context,
    it: &Obj,
) -> crate::error::JsResult<(Value, bool)> {
    // 先取出并释放 iterator 的借用，避免 getter 副作用重入时冲突
    let (arr, kind, i) = {
        let b = it.borrow();
        match &b.slots {
            Slots::ArrayIter(cell) => {
                let d = cell.borrow();
                (d.0.clone(), d.1, d.2)
            }
            _ => return Err(ctx.type_error("not an array iterator")),
        }
    };
    // 每次 next 都重新读取 length（规范要求的副作用语义）
    let len = array_length(ctx, &arr);
    if i as f64 >= len {
        return Ok((Value::Undefined, true));
    }
    // 索引推进写回（在读取元素之前，匹配规范 next 的 Index 递增时机）
    {
        let b = it.borrow();
        if let Slots::ArrayIter(cell) = &b.slots {
            cell.borrow_mut().2 = i + 1;
        }
    }
    let v = get_elem(ctx, &arr, i).unwrap_or(Value::Undefined);
    let out = match kind {
        0 => Value::int(i as i64),                 // Keys
        1 => v,                                     // Values
        2 => Value::Object(ctx.new_array(vec![Value::int(i as i64), v])), // Entries
        _ => Value::Undefined,
    };
    Ok((out, false))
}

/// Create a lazy array iterator object.
///
/// 规范（ArrayIterator）要求每次 next 时才读取目标 length 与对应元素：
/// 既避免对 `length: 2**32+1` 这类超大值一次性预分配导致 OOM，也满足
/// getter 有副作用的测试（如 next 时读取 length 触发嵌套 next）。
pub fn array_iterator_for(ctx: &mut Context, arr: &Obj, kind: ArrayIterKind) -> Obj {
    let proto = ctx.intrinsics.array_iter_proto.clone();
    let o = Obj::ordinary(Some(proto), ClassTag::InternalIter);
    let kind_u8 = match kind {
        ArrayIterKind::Keys => 0u8,
        ArrayIterKind::Values => 1u8,
        ArrayIterKind::Entries => 2u8,
    };
    o.borrow_mut().slots = Slots::ArrayIter(RefCell::new((arr.clone(), kind_u8, 0)));
    let next_fn = ctx.new_native_fn("next", 0, Rc::new(
        move |ctx: &mut Context, this: Value, _args: Vec<Value>| {
            let it = this.as_object().ok_or_else(|| ctx.type_error("not an iterator"))?;
            let (v, done) = lazy_array_iter_next(ctx, &it)?;
            Ok(Value::Object(crate::ops::create_iter_result(ctx, v, done)))
        },
    ));
    let iter_proto = ctx.intrinsics.iter_proto.clone();
    let next_symbol_iter = PropKey::Sym(ctx.well_known.iterator.clone());
    // iterator object: [Symbol.iterator] → self, next
    o.borrow_mut().props.set(
        PropKey::from_str("next"),
        Prop::data(next_fn, true, false, true),
    );
    let self_fn = make_self_iterator(ctx, iter_proto);
    o.borrow_mut().props.set(next_symbol_iter, Prop::data(self_fn, true, false, true));
    o
}

/// %IteratorPrototype%[Symbol.iterator] → returns this.
pub fn make_self_iterator(ctx: &mut Context, iter_proto: Obj) -> Value {
    let _ = iter_proto;
    ctx.new_native_fn("[Symbol.iterator]", 0, Rc::new(
        |_ctx: &mut Context, this: Value, _args: Vec<Value>| Ok(this),
    ))
}

pub fn string_code_points(s: &JsString) -> Vec<char> {
    char::decode_utf16(s.units().iter().copied())
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .collect()
}

fn slice_index(arg: Option<&Value>, len: f64, default: f64) -> f64 {
    match arg {
        None | Some(Value::Undefined) => default,
        Some(v) => {
            let n = match v {
                Value::Number(n) => *n,
                Value::String(_) | Value::Object(_) | Value::Symbol(_) => f64::NAN,
                Value::Bool(b) => {
                    if *b {
                        1.0
                    } else {
                        0.0
                    }
                }
                Value::Null => 0.0,
                _ => 0.0,
            };
            if n.is_nan() || n == 0.0 {
                0.0
            } else if n < 0.0 {
                (len + n).max(0.0)
            } else {
                n.min(len)
            }
        }
    }
}

fn sort_values(ctx: &mut Context, items: &mut Vec<Value>, cmp: Option<Value>) -> JsResult<()> {
    // insertion sort with JS comparator semantics (stable, adequate for scripts)
    for i in 1..items.len() {
        let mut j = i;
        while j > 0 {
            let less = match &cmp {
                Some(f) => {
                    let r = ctx.call_value(
                        f.clone(),
                        Value::Undefined,
                        vec![items[j - 1].clone(), items[j].clone()],
                    )?;
                    let n = crate::ops::to_number(ctx, r)?;
                    n < 0.0
                }
                None => {
                    let a = crate::ops::to_string(ctx, items[j - 1].clone())?;
                    let b = crate::ops::to_string(ctx, items[j].clone())?;
                    a.units() < b.units()
                }
            };
            if less {
                items.swap(j - 1, j);
                j -= 1;
            } else {
                break;
            }
        }
    }
    Ok(())
}
