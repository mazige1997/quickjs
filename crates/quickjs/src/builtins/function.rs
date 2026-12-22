//! Function builtin (call/apply/bind/toString).

use crate::realm::Context;
use crate::value::*;
use std::rc::Rc;

pub fn install(ctx: &mut Context, function_proto: &Obj) {
    let proto = function_proto.clone();

    // call
    let call_fn = ctx.new_native_fn("call", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let f = match &this {
                Value::Object(o) if o.borrow().class == ClassTag::Function => this.clone(),
                _ => return Err(ctx.type_error("Function.prototype.call called on non-function")),
            };
            let this_arg = args.first().cloned().unwrap_or(Value::Undefined);
            ctx.call_value(f, this_arg, args.iter().skip(1).cloned().collect())
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("call"),
        Prop::data(call_fn, true, false, true),
    );

    // apply
    let apply_fn = ctx.new_native_fn("apply", 2, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let f = match &this {
                Value::Object(o) if o.borrow().class == ClassTag::Function => this.clone(),
                _ => return Err(ctx.type_error("Function.prototype.apply called on non-function")),
            };
            let this_arg = args.first().cloned().unwrap_or(Value::Undefined);
            let call_args = match args.get(1) {
                None | Some(Value::Undefined) | Some(Value::Null) => Vec::new(),
                Some(Value::Object(arr)) => {
                    let len_v = crate::ops::get_prop(ctx, arr, &PropKey::from_str("length"))?;
                    let len = crate::ops::to_length(ctx, len_v)? as usize;
                    let mut out = Vec::with_capacity(len);
                    for i in 0..len {
                        out.push(crate::ops::get_prop(
                            ctx,
                            arr,
                            &PropKey::Str(JsString::from_str(&i.to_string())),
                        )?);
                    }
                    out
                }
                Some(_) => return Err(ctx.type_error("CreateListFromArrayLike called on non-object")),
            };
            ctx.call_value(f, this_arg, call_args)
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("apply"),
        Prop::data(apply_fn, true, false, true),
    );

    // bind
    let bind_fn = ctx.new_native_fn("bind", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let f = match &this {
                Value::Object(o) if o.borrow().class == ClassTag::Function => this.clone(),
                _ => return Err(ctx.type_error("Function.prototype.bind called on non-function")),
            };
            let this_arg = args.first().cloned().unwrap_or(Value::Undefined);
            let bound_args: Vec<Value> = args.iter().skip(1).cloned().collect();
            let f_obj = match &f { Value::Object(o) => o.clone(), _ => unreachable!() };
            let name = crate::ops::get_prop(ctx, &f_obj, &PropKey::from_str("name"))?;
            let name_s = crate::ops::to_string(ctx, name)?.to_string_lossy();
            let bound = ctx.new_native_fn(&format!("bound {}", name_s), 0, Rc::new(
                move |ctx: &mut Context, _this2: Value, call_args: Vec<Value>| {
                    let mut all = bound_args.clone();
                    all.extend(call_args);
                    ctx.call_value(f.clone(), this_arg.clone(), all)
                },
            ));
            Ok(bound)
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("bind"),
        Prop::data(bind_fn, true, false, true),
    );

    // toString
    let tostr = ctx.new_native_fn("toString", 0, Rc::new(
        |_ctx: &mut Context, this: Value, _args: Vec<Value>| {
            if let Value::Object(o) = &this {
                let b = o.borrow();
                if b.class == ClassTag::Function {
                    if let Slots::Function(fd) = &b.slots {
                        let name = fd.name.to_string_lossy();
                        let src = if name.is_empty() {
                            "function () { [native code] }".to_string()
                        } else {
                            format!("function {}() {{ [native code] }}", name)
                        };
                        return Ok(Value::str(&src));
                    }
                }
            }
            Ok(Value::str("function () { [native code] }"))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("toString"),
        Prop::data(tostr, true, false, true),
    );

    // Function constructor (creates a function from source — eval-style)
    let fctor = ctx.intrinsics.function_ctor.clone();
    fctor.borrow_mut().slots = Slots::Function(FunctionData {
        name: JsString::from_str("Function"),
        length: 1,
        kind: FunctionKind::Native(Rc::new(
            |ctx: &mut Context, _this: Value, args: Vec<Value>| {
                let mut params = String::new();
                if args.len() > 1 {
                    let parts: Result<Vec<String>, _> = args[..args.len() - 1]
                        .iter()
                        .map(|v| crate::ops::to_string(ctx, v.clone()).map(|s| s.to_string_lossy()))
                        .collect();
                    params = parts?.join(",");
                }
                let body = match args.last() {
                    Some(v) => crate::ops::to_string(ctx, v.clone())?.to_string_lossy(),
                    None => String::new(),
                };
                let src = format!("(function ({}) {{\n{}\n}})", params, body);
                let prev_strict = ctx.strict;
                ctx.strict = false;
                let r = ctx.eval_with_options(&src, false);
                ctx.strict = prev_strict;
                r
            },
        )),
    });
    fctor.borrow_mut().props.set(
        PropKey::from_str("prototype"),
        Prop::data(Value::Object(proto.clone()), false, false, false),
    );

    // Symbol.hasInstance on Function.prototype: default instanceof behavior
    let has_instance = ctx.well_known.has_instance.clone();
    let hi_fn = ctx.new_native_fn("[Symbol.hasInstance]", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            // ordinary instanceof semantics
            let this_obj = match &this { Value::Object(o) => o.clone(), _ => return Ok(Value::Bool(false)) };
            let ctor_proto = crate::ops::get_prop(ctx, &this_obj, &PropKey::from_str("prototype"))?;
            let ctor_proto = match ctor_proto {
                Value::Object(p) => p,
                _ => return Ok(Value::Bool(false)),
            };
            let mut proto = match args.first() {
                Some(Value::Object(o)) => o.borrow().prototype.clone(),
                _ => None,
            };
            while let Some(p) = proto {
                if p.ptr_eq(&ctor_proto) {
                    return Ok(Value::Bool(true));
                }
                proto = p.borrow().prototype.clone();
            }
            Ok(Value::Bool(false))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::Sym(has_instance),
        Prop::data(hi_fn, false, false, true),
    );
}
