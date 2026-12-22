//! Promise builtin + async/await driving (js_promise.c equivalent).

use crate::error::JsResult;
use crate::interp::{Frame, RunResult};
use crate::realm::Context;
use crate::value::*;
use std::cell::RefCell;
use std::rc::Rc;

pub struct ReactionEntry {
    pub on_fulfilled: Option<Value>,
    pub on_rejected: Option<Value>,
    pub capability: Option<Obj>,
    pub async_resume: Option<Box<dyn FnOnce(&mut Context, Result<Value, Value>)>>,
}

pub fn is_promise(v: &Value) -> bool {
    matches!(v, Value::Object(o) if o.borrow().class == ClassTag::Promise)
}

pub fn new_promise(ctx: &mut Context) -> Obj {
    let proto = ctx.intrinsics.promise_proto.clone();
    let p = Obj::ordinary(Some(proto), ClassTag::Promise);
    p.borrow_mut().slots = Slots::Promise(RefCell::new(PromiseData {
        state: PromiseState::Pending { reactions: Vec::new() },
        handled: true,
    }));
    p
}

fn promise_data(p: &Obj) -> std::cell::RefMut<'_, PromiseData> {
    let cell = std::cell::RefMut::map(p.borrow_mut(), |o: &mut Object| match &mut o.slots {
        Slots::Promise(d) => d,
        _ => panic!("not a promise"),
    });
    std::cell::RefMut::map(cell, |c: &mut std::cell::RefCell<PromiseData>| c.get_mut())
}

fn native_resolve(ctx: &mut Context, p: &Obj) -> Value {
    let pc = p.clone();
    ctx.new_native_fn("resolve", 1, Rc::new(
        move |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let v = args.first().cloned().unwrap_or(Value::Undefined);
            resolve_promise(ctx, &pc, v);
            Ok(Value::Undefined)
        },
    ))
}

fn native_reject(ctx: &mut Context, p: &Obj) -> Value {
    let pc = p.clone();
    ctx.new_native_fn("reject", 1, Rc::new(
        move |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let v = args.first().cloned().unwrap_or(Value::Undefined);
            reject_promise(ctx, &pc, v);
            Ok(Value::Undefined)
        },
    ))
}

pub fn resolve_promise(ctx: &mut Context, p: &Obj, v: Value) {
    {
        let d = promise_data(p);
        if !matches!(d.state, PromiseState::Pending { .. }) {
            return;
        }
        if let Value::Object(o) = &v {
            if o.ptr_eq(p) {
                return;
            }
        }
    }
    // thenable unwrap (includes native Promise instances, per spec)
    if let Value::Object(o) = &v {
        let then = crate::ops::get_prop(ctx, o, &PropKey::from_str("then")).unwrap_or(Value::Undefined);
        if then.is_callable() {
            let resolve = native_resolve(ctx, p);
            let reject = native_reject(ctx, p);
            let r = ctx.call_value(then, v.clone(), vec![resolve, reject]);
            if let Err(e) = r {
                reject_promise(ctx, p, e);
            }
            return;
        }
    }
    settle(ctx, p, Ok(v));
}

pub fn reject_promise(ctx: &mut Context, p: &Obj, v: Value) {
    {
        let d = promise_data(p);
        if !matches!(d.state, PromiseState::Pending { .. }) {
            return;
        }
    }
    settle(ctx, p, Err(v));
}

fn settle(ctx: &mut Context, p: &Obj, result: Result<Value, Value>) {
    let reactions = {
        let mut d = promise_data(p);
        match std::mem::replace(
            &mut d.state,
            if result.is_ok() {
                PromiseState::Fulfilled(Value::Undefined)
            } else {
                PromiseState::Rejected(Value::Undefined)
            },
        ) {
            PromiseState::Pending { reactions } => {
                match &result {
                    Ok(v) => d.state = PromiseState::Fulfilled(v.clone()),
                    Err(e) => {
                        d.state = PromiseState::Rejected(e.clone());
                        d.handled = false;
                    }
                }
                reactions
            }
            previous => {
                d.state = previous; // already settled: keep original
                Vec::new()
            }
        }
    };
    for r in reactions {
        enqueue_reaction(ctx, r, result.clone());
    }
}

fn enqueue_reaction(ctx: &mut Context, r: ReactionEntry, result: Result<Value, Value>) {
    ctx.enqueue_job(Box::new(move |ctx: &mut Context| {
        run_reaction(ctx, r, result);
    }));
}

fn run_reaction(ctx: &mut Context, r: ReactionEntry, result: Result<Value, Value>) {
    if let Some(resume) = r.async_resume {
        resume(ctx, result);
        return;
    }
    let handler = match &result {
        Ok(_) => r.on_fulfilled.clone(),
        Err(_) => r.on_rejected.clone(),
    };
    match (handler, &result) {
        (Some(f), _) => {
            let arg = match &result {
                Ok(v) => v.clone(),
                Err(e) => e.clone(),
            };
            match ctx.call_value(f, Value::Undefined, vec![arg]) {
                Ok(v) => {
                    if let Some(c) = r.capability {
                        resolve_promise(ctx, &c, v);
                    }
                }
                Err(e) => {
                    if let Some(c) = r.capability {
                        reject_promise(ctx, &c, e);
                    }
                }
            }
        }
        (None, Ok(v)) => {
            if let Some(c) = r.capability {
                resolve_promise(ctx, &c, v.clone());
            }
        }
        (None, Err(e)) => {
            if let Some(c) = r.capability {
                reject_promise(ctx, &c, e.clone());
            }
        }
    }
}

pub fn add_reaction(ctx: &mut Context, p: &Obj, r: ReactionEntry) {
    let mut r = r;
    let settled: Option<Result<Value, Value>> = {
        let mut d = promise_data(p);
        match &d.state {
            PromiseState::Pending { .. } => {
                if let PromiseState::Pending { reactions } = &mut d.state {
                    reactions.push(r);
                    return;
                }
                None
            }
            PromiseState::Fulfilled(v) => Some(Ok(v.clone())),
            PromiseState::Rejected(e) => Some(Err(e.clone())),
        }
    };
    if let Some(result) = settled {
        enqueue_reaction(ctx, r, result);
    }
}

pub fn drive_async(ctx: &mut Context, frame: Frame, promise: Obj) -> JsResult<Value> {
    let module_name = frame.module_name.clone();
    let mut frames = vec![frame];
    match crate::interp::run(ctx, &mut frames) {
        RunResult::Completed(v) => {
            resolve_promise(ctx, &promise, v);
            if let Some(name) = module_name {
                ctx.mark_module_evaluated(&name, true);
            }
            Ok(Value::Object(promise))
        }
        RunResult::Thrown(e) => {
            reject_promise(ctx, &promise, e);
            if let Some(name) = module_name {
                ctx.mark_module_evaluated(&name, false);
            }
            Ok(Value::Object(promise))
        }
        RunResult::Awaited(value) => {
            let frame = frames.pop().expect("frame");
            await_suspend(ctx, frame, value);
            Ok(Value::Object(promise))
        }
        RunResult::Yielded(_) => Err(ctx.type_error("yield inside async function")),
    }
}

pub fn await_suspend(ctx: &mut Context, frame: Frame, value: Value) {
    let then_fn: Option<Value> = (|| {
        if let Value::Object(o) = &value {
            let then = crate::ops::get_prop(ctx, o, &PropKey::from_str("then")).ok()?;
            if then.is_callable() {
                return Some(then);
            }
        }
        None
    })();
    if let Some(then) = then_fn {
        let ok_fn = make_resume_native(ctx, frame.clone(), true);
        let err_fn = make_resume_native(ctx, frame, false);
        let _ = ctx.call_value(then, value, vec![ok_fn, err_fn]);
    } else {
        ctx.enqueue_job(Box::new(move |ctx: &mut Context| {
            resume_frame(ctx, frame, Ok(value));
        }));
    }
}

fn make_resume_native(ctx: &mut Context, frame: Frame, is_ok: bool) -> Value {
    ctx.new_native_fn("", 1, Rc::new(
        move |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let f2 = frame.clone();
            let v = args.first().cloned().unwrap_or(Value::Undefined);
            let result = if is_ok { Ok(v) } else { Err(v) };
            resume_frame(ctx, f2, result);
            Ok(Value::Undefined)
        },
    ))
}

pub fn resume_frame(ctx: &mut Context, frame: Frame, result: Result<Value, Value>) {
    let promise = frame.async_promise.clone();
    let module_name = frame.module_name.clone();
    let mut frames = vec![frame];
    match result {
        Ok(v) => frames[0].stack.push(v),
        Err(e) => crate::interp::throw_into(ctx, &mut frames, e),
    }
    match crate::interp::run(ctx, &mut frames) {
        RunResult::Completed(v) => {
            if let Some(p) = promise {
                resolve_promise(ctx, &p, v);
            }
            if let Some(name) = module_name {
                ctx.mark_module_evaluated(&name, true);
            }
        }
        RunResult::Thrown(e) => {
            if let Some(p) = promise {
                reject_promise(ctx, &p, e);
            }
            if let Some(name) = module_name {
                ctx.mark_module_evaluated(&name, false);
            }
        }
        RunResult::Awaited(value) => {
            let frame = frames.pop().expect("frame");
            await_suspend(ctx, frame, value);
        }
        RunResult::Yielded(_) => {}
    }
}

pub fn install(ctx: &mut Context) {
    let proto = ctx.intrinsics.promise_proto.clone();
    let ctor = ctx.intrinsics.promise_ctor.clone();

    ctor.borrow_mut().slots = Slots::Function(FunctionData {
        name: JsString::from_str("Promise"),
        length: 1,
        kind: FunctionKind::Native(Rc::new(
            |ctx: &mut Context, _this: Value, args: Vec<Value>| {
                let p = new_promise(ctx);
                if let Some(executor) = args.first() {
                    if executor.is_callable() {
                        let resolve = native_resolve(ctx, &p);
                        let reject = native_reject(ctx, &p);
                        let r = ctx.call_value(executor.clone(), Value::Undefined, vec![resolve, reject]);
                        if let Err(e) = r {
                            reject_promise(ctx, &p, e);
                        }
                    }
                }
                Ok(Value::Object(p))
            },
        )),
    });
    ctor.borrow_mut().props.set(
        PropKey::from_str("prototype"),
        Prop::data(Value::Object(proto.clone()), false, false, false),
    );

    let resolve_fn = ctx.new_native_fn("resolve", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let v = args.first().cloned().unwrap_or(Value::Undefined);
            if is_promise(&v) {
                return Ok(v);
            }
            let p = new_promise(ctx);
            resolve_promise(ctx, &p, v);
            Ok(Value::Object(p))
        },
    ));
    ctor.borrow_mut().props.set(
        PropKey::from_str("resolve"),
        Prop::data(resolve_fn, true, false, true),
    );

    let reject_fn = ctx.new_native_fn("reject", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let v = args.first().cloned().unwrap_or(Value::Undefined);
            let p = new_promise(ctx);
            reject_promise(ctx, &p, v);
            Ok(Value::Object(p))
        },
    ));
    ctor.borrow_mut().props.set(
        PropKey::from_str("reject"),
        Prop::data(reject_fn, true, false, true),
    );

    let all_fn = ctx.new_native_fn("all", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let src = args.first().cloned().unwrap_or(Value::Undefined);
            let out_p = new_promise(ctx);
            let iter = crate::ops::get_iterator(ctx, src, false)?;
            let items: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
            let remaining = Rc::new(std::cell::Cell::new(0usize));
            let done = Rc::new(std::cell::Cell::new(false));
            let mut count = 0usize;
            loop {
                let r = crate::ops::iterator_next(ctx, &iter, None)?;
                if crate::ops::iter_result_done(ctx, &r)? {
                    break;
                }
                let v = crate::ops::iter_result_value(ctx, &r)?;
                let idx = count;
                count += 1;
                items.borrow_mut().push(Value::Undefined);
                remaining.set(remaining.get() + 1);
                let items2 = items.clone();
                let remaining2 = remaining.clone();
                let out2 = out_p.clone();
                let done2 = done.clone();
                let elem_p = new_promise(ctx);
                resolve_promise(ctx, &elem_p, v);
                add_reaction(ctx, &elem_p, ReactionEntry {
                    on_fulfilled: None,
                    on_rejected: None,
                    capability: None,
                    async_resume: Some(Box::new(move |ctx: &mut Context, result| {
                        if done2.get() {
                            return;
                        }
                        match result {
                            Ok(v) => {
                                items2.borrow_mut()[idx] = v;
                                remaining2.set(remaining2.get().saturating_sub(1));
                                if remaining2.get() == 0 {
                                    done2.set(true);
                                    let vals = items2.borrow().clone();
                                    resolve_promise(ctx, &out2, Value::Object(ctx.new_array(vals)));
                                }
                            }
                            Err(e) => {
                                done2.set(true);
                                reject_promise(ctx, &out2, e);
                            }
                        }
                    })),
                });
            }
            if count == 0 {
                resolve_promise(ctx, &out_p, Value::Object(ctx.new_array(vec![])));
            }
            Ok(Value::Object(out_p))
        },
    ));
    ctor.borrow_mut().props.set(
        PropKey::from_str("all"),
        Prop::data(all_fn, true, false, true),
    );

    let race_fn = ctx.new_native_fn("race", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let src = args.first().cloned().unwrap_or(Value::Undefined);
            let out_p = new_promise(ctx);
            let done = Rc::new(std::cell::Cell::new(false));
            let iter = crate::ops::get_iterator(ctx, src, false)?;
            loop {
                let r = crate::ops::iterator_next(ctx, &iter, None)?;
                if crate::ops::iter_result_done(ctx, &r)? {
                    break;
                }
                let v = crate::ops::iter_result_value(ctx, &r)?;
                let out2 = out_p.clone();
                let done2 = done.clone();
                let elem_p = new_promise(ctx);
                resolve_promise(ctx, &elem_p, v);
                add_reaction(ctx, &elem_p, ReactionEntry {
                    on_fulfilled: None,
                    on_rejected: None,
                    capability: None,
                    async_resume: Some(Box::new(move |ctx: &mut Context, result| {
                        if done2.get() {
                            return;
                        }
                        done2.set(true);
                        match result {
                            Ok(v) => resolve_promise(ctx, &out2, v),
                            Err(e) => reject_promise(ctx, &out2, e),
                        }
                    })),
                });
            }
            Ok(Value::Object(out_p))
        },
    ));
    ctor.borrow_mut().props.set(
        PropKey::from_str("race"),
        Prop::data(race_fn, true, false, true),
    );

    let all_settled_fn = ctx.new_native_fn("allSettled", 1, Rc::new(
        |ctx: &mut Context, _this: Value, args: Vec<Value>| {
            let src = args.first().cloned().unwrap_or(Value::Undefined);
            let out_p = new_promise(ctx);
            let iter = crate::ops::get_iterator(ctx, src, false)?;
            let items: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
            let remaining = Rc::new(std::cell::Cell::new(0usize));
            let mut count = 0usize;
            loop {
                let r = crate::ops::iterator_next(ctx, &iter, None)?;
                if crate::ops::iter_result_done(ctx, &r)? {
                    break;
                }
                let v = crate::ops::iter_result_value(ctx, &r)?;
                let idx = count;
                count += 1;
                items.borrow_mut().push(Value::Undefined);
                remaining.set(remaining.get() + 1);
                let items2 = items.clone();
                let remaining2 = remaining.clone();
                let out2 = out_p.clone();
                let elem_p = new_promise(ctx);
                resolve_promise(ctx, &elem_p, v);
                add_reaction(ctx, &elem_p, ReactionEntry {
                    on_fulfilled: None,
                    on_rejected: None,
                    capability: None,
                    async_resume: Some(Box::new(move |ctx: &mut Context, result| {
                        let entry = match result {
                            Ok(v) => {
                                let o = ctx.new_object();
                                o.borrow_mut().props.set(
                                    PropKey::from_str("status"),
                                    Prop::data(Value::str("fulfilled"), true, true, true),
                                );
                                o.borrow_mut().props.set(
                                    PropKey::from_str("value"),
                                    Prop::data(v, true, false, true),
                                );
                                Value::Object(o)
                            }
                            Err(e) => {
                                let o = ctx.new_object();
                                o.borrow_mut().props.set(
                                    PropKey::from_str("status"),
                                    Prop::data(Value::str("rejected"), true, true, true),
                                );
                                o.borrow_mut().props.set(
                                    PropKey::from_str("reason"),
                                    Prop::data(e, true, false, true),
                                );
                                Value::Object(o)
                            }
                        };
                        items2.borrow_mut()[idx] = entry;
                        remaining2.set(remaining2.get().saturating_sub(1));
                        if remaining2.get() == 0 {
                            let vals = items2.borrow().clone();
                            resolve_promise(ctx, &out2, Value::Object(ctx.new_array(vals)));
                        }
                    })),
                });
            }
            if count == 0 {
                resolve_promise(ctx, &out_p, Value::Object(ctx.new_array(vec![])));
            }
            Ok(Value::Object(out_p))
        },
    ));
    ctor.borrow_mut().props.set(
        PropKey::from_str("allSettled"),
        Prop::data(all_settled_fn, true, false, true),
    );

    let then_fn = ctx.new_native_fn("then", 2, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let on_f = args.first().cloned().filter(|v| v.is_callable());
            let on_r = args.get(1).cloned().filter(|v| v.is_callable());
            let p = match &this {
                Value::Object(o) if o.borrow().class == ClassTag::Promise => o.clone(),
                _ => return Err(ctx.type_error("Promise.prototype.then called on non-promise")),
            };
            let cap = new_promise(ctx);
            add_reaction(ctx, &p, ReactionEntry {
                on_fulfilled: on_f,
                on_rejected: on_r,
                capability: Some(cap.clone()),
                async_resume: None,
            });
            Ok(Value::Object(cap))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("then"),
        Prop::data(then_fn, true, false, true),
    );

    let catch_fn = ctx.new_native_fn("catch", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let p = match &this {
                Value::Object(o) if o.borrow().class == ClassTag::Promise => o.clone(),
                _ => return Err(ctx.type_error("Promise.prototype.catch called on non-promise")),
            };
            let cap = new_promise(ctx);
            add_reaction(ctx, &p, ReactionEntry {
                on_fulfilled: None,
                on_rejected: args.first().cloned().filter(|v| v.is_callable()),
                capability: Some(cap.clone()),
                async_resume: None,
            });
            Ok(Value::Object(cap))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("catch"),
        Prop::data(catch_fn, true, false, true),
    );

    let finally_fn = ctx.new_native_fn("finally", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let on_f = args.first().cloned().filter(|v| v.is_callable());
            let p = match &this {
                Value::Object(o) if o.borrow().class == ClassTag::Promise => o.clone(),
                _ => return Err(ctx.type_error("Promise.prototype.finally called on non-promise")),
            };
            let cap = new_promise(ctx);
            match on_f {
                Some(f) => {
                    let cap = cap.clone();
                    let f2 = f.clone();
                    let wrapper_ok = ctx.new_native_fn("", 0, Rc::new(
                        move |ctx: &mut Context, _t: Value, a: Vec<Value>| {
                            let _ = ctx.call_value(f2.clone(), Value::Undefined, vec![])?;
                            Ok(a.first().cloned().unwrap_or(Value::Undefined))
                        },
                    ));
                    let f3 = f.clone();
                    let wrapper_err = ctx.new_native_fn("", 0, Rc::new(
                        move |ctx: &mut Context, _t: Value, a: Vec<Value>| {
                            let _ = ctx.call_value(f3.clone(), Value::Undefined, vec![])?;
                            Err(a.first().cloned().unwrap_or(Value::Undefined))
                        },
                    ));
                    add_reaction(ctx, &p, ReactionEntry {
                        on_fulfilled: Some(wrapper_ok),
                        on_rejected: Some(wrapper_err),
                        capability: Some(cap),
                        async_resume: None,
                    });
                }
                None => {
                    add_reaction(ctx, &p, ReactionEntry {
                        on_fulfilled: None,
                        on_rejected: None,
                        capability: Some(cap.clone()),
                        async_resume: None,
                    });
                }
            }
            Ok(Value::Object(cap))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("finally"),
        Prop::data(finally_fn, true, false, true),
    );
}
