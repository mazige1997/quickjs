//! Generator builtin (js_generator.c equivalent).

use crate::error::JsResult;
use crate::interp::{Frame, RunResult};
use crate::realm::Context;
use crate::value::*;
use std::rc::Rc;

pub fn set_initial_frame(gen: &Obj, frame: Frame) {
    match &mut gen.borrow_mut().slots {
        Slots::Generator(d) => {
            d.borrow_mut().initial_frame = Some(frame);
        }
        _ => panic!("not a generator"),
    }
}

fn gen_data(gen: &Obj) -> std::cell::RefMut<'_, GeneratorData> {
    let cell = std::cell::RefMut::map(gen.borrow_mut(), |o: &mut Object| match &mut o.slots {
        Slots::Generator(d) => d,
        _ => panic!("not a generator"),
    });
    std::cell::RefMut::map(cell, |c: &mut std::cell::RefCell<GeneratorData>| c.get_mut())
}

fn take_frame(gen: &Obj) -> Frame {
    let mut d = gen_data(gen);
    match &d.state {
        GeneratorState::SuspendedStart => {
            d.state = GeneratorState::Running;
            d.initial_frame.take().expect("initial frame")
        }
        GeneratorState::Suspended(frame) => {
            let mut frame = (**frame).clone_shallow();
            d.state = GeneratorState::Running;
            frame
        }
        GeneratorState::Running => panic!("generator running"),
        GeneratorState::Completed { .. } => panic!("generator completed"),
    }
}

impl Frame {
    fn clone_shallow(&self) -> Frame {
        Frame {
            code: self.code.clone(),
            env: self.env.clone(),
            this: self.this.clone(),
            stack: self.stack.clone(),
            locals: self.locals.clone(),
            pc: self.pc,
            args: self.args.clone(),
            args_stack: self.args_stack.clone(),
            try_stack: self.try_stack.clone(),
            open_iters: self.open_iters.clone(),
            env_depth: self.env_depth,
            home_obj: self.home_obj.clone(),
            new_target: self.new_target.clone(),
            closure_obj: self.closure_obj.clone(),
            super_called: self.super_called,
            fields_inited: self.fields_inited,
            async_promise: None,
            is_module_body: false,
            module_name: self.module_name.clone(),
            result_cell: None,
        }
    }
}

fn save_frame(gen: &Obj, frame: Frame, result: Option<Value>) {
    let mut d = gen_data(gen);
    match result {
        None => {
            d.state = GeneratorState::Suspended(Box::new(frame));
        }
        Some(v) => {
            d.state = GeneratorState::Completed { result: Some(v) };
        }
    }
}

fn mark_completed(gen: &Obj, result: Option<Value>) {
    let mut d = gen_data(gen);
    d.state = GeneratorState::Completed { result };
}

/// Run a generator frame until yield/completion.
fn drive(ctx: &mut Context, gen: &Obj, mut frame: Frame, throw_in: Option<Value>) -> JsResult<Value> {
    let mut frames = vec![frame];
    if let Some(e) = throw_in {
        crate::interp::throw_into(ctx, &mut frames, e);
    }
    match crate::interp::run(ctx, &mut frames) {
        RunResult::Yielded(v) => {
            let frame = frames.pop().expect("frame");
            save_frame(gen, frame, None);
            Ok(Value::Object(crate::ops::create_iter_result(ctx, v, false)))
        }
        RunResult::Completed(v) => {
            mark_completed(gen, Some(v.clone()));
            Ok(Value::Object(crate::ops::create_iter_result(ctx, v, true)))
        }
        RunResult::Thrown(e) => {
            mark_completed(gen, None);
            Err(e)
        }
        RunResult::Awaited(_) => {
            mark_completed(gen, None);
            Err(ctx.type_error("await in generator body is not supported"))
        }
    }
}

pub fn install(ctx: &mut Context) {
    // %IteratorPrototype%[Symbol.iterator] = self
    let iter_proto = ctx.intrinsics.iter_proto.clone();
    let self_fn = crate::builtins::array::make_self_iterator(ctx, iter_proto.clone());
    iter_proto.borrow_mut().props.set(
        PropKey::Sym(ctx.well_known.iterator.clone()),
        Prop::data(self_fn, true, false, true),
    );

    let proto = ctx.intrinsics.generator_proto.clone();

    let next_fn = ctx.new_native_fn("next", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let gen = match &this {
                Value::Object(o) if o.borrow().class == ClassTag::Generator => o.clone(),
                _ => return Err(ctx.type_error("next called on non-generator")),
            };
            let state = gen_data(&gen).state_tag();
            match state {
                0 => {
                    // SuspendedStart: start with optional sent value (ignored)
                    let frame = take_frame(&gen);
                    let sent = args.first().cloned().unwrap_or(Value::Undefined);
                    if !sent.is_undefined() {
                        // value sent to a not-yet-started generator is ignored
                    }
                    drive(ctx, &gen, frame, None)
                }
                1 => {
                    let mut frame = take_frame(&gen);
                    let sent = args.first().cloned().unwrap_or(Value::Undefined);
                    frame.stack.push(sent);
                    drive(ctx, &gen, frame, None)
                }
                2 => {
                    let d = gen_data(&gen);
                    match &d.state {
                        GeneratorState::Completed { result } => Ok(Value::Object(
                            crate::ops::create_iter_result(
                                ctx,
                                result.clone().unwrap_or(Value::Undefined),
                                true,
                            ),
                        )),
                        _ => unreachable!(),
                    }
                }
                _ => Err(ctx.type_error("generator is running")),
            }
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("next"),
        Prop::data(next_fn, true, false, true),
    );

    let return_fn = ctx.new_native_fn("return", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let gen = match &this {
                Value::Object(o) if o.borrow().class == ClassTag::Generator => o.clone(),
                _ => return Err(ctx.type_error("return called on non-generator")),
            };
            let v = args.first().cloned().unwrap_or(Value::Undefined);
            let state = gen_data(&gen).state_tag();
            if state == 2 {
                let d = gen_data(&gen);
                match &d.state {
                    GeneratorState::Completed { result } => {
                        return Ok(Value::Object(crate::ops::create_iter_result(
                            ctx,
                            result.clone().unwrap_or(Value::Undefined),
                            true,
                        )))
                    }
                    _ => unreachable!(),
                }
            }
            if state == 0 {
                // never started: consume initial frame, close its iterators
                let frame = take_frame(&gen);
                for it in frame.open_iters.iter().rev() {
                    if let Value::Object(o) = it {
                        let _ = crate::ops::iterator_close(ctx, o);
                    }
                }
            } else {
                let frame = take_frame(&gen);
                for it in frame.open_iters.iter().rev() {
                    if let Value::Object(o) = it {
                        let _ = crate::ops::iterator_close(ctx, o);
                    }
                }
            }
            mark_completed(&gen, Some(v.clone()));
            Ok(Value::Object(crate::ops::create_iter_result(ctx, v, true)))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("return"),
        Prop::data(return_fn, true, false, true),
    );

    let throw_fn = ctx.new_native_fn("throw", 1, Rc::new(
        |ctx: &mut Context, this: Value, args: Vec<Value>| {
            let gen = match &this {
                Value::Object(o) if o.borrow().class == ClassTag::Generator => o.clone(),
                _ => return Err(ctx.type_error("throw called on non-generator")),
            };
            let e = args.first().cloned().unwrap_or(Value::Undefined);
            let state = gen_data(&gen).state_tag();
            if state == 2 {
                return Err(e);
            }
            let frame = take_frame(&gen);
            drive(ctx, &gen, frame, Some(e))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::from_str("throw"),
        Prop::data(throw_fn, true, false, true),
    );

    let tostr = ctx.new_native_fn("toString", 0, Rc::new(
        |_ctx: &mut Context, this: Value, _args: Vec<Value>| {
            let name = match &this {
                Value::Object(o) => o
                    .borrow()
                    .props
                    .get(&PropKey::from_str("name"))
                    .map(|p| p.value.clone())
                    .unwrap_or(Value::Undefined),
                _ => Value::Undefined,
            };
            let _ = name;
            Ok(Value::str("[object Generator]"))
        },
    ));
    proto.borrow_mut().props.set(
        PropKey::Sym(ctx.well_known.to_string_tag.clone()),
        Prop::data(Value::str("Generator"), false, false, true),
    );
    proto.borrow_mut().props.set(
        PropKey::from_str("toString"),
        Prop::data(tostr, true, false, true),
    );
}

impl GeneratorData {
    /// 0=SuspendedStart, 1=Suspended, 2=Completed, 3=Running
    fn state_tag(&self) -> u8 {
        match &self.state {
            GeneratorState::SuspendedStart => 0,
            GeneratorState::Suspended(_) => 1,
            GeneratorState::Completed { .. } => 2,
            GeneratorState::Running => 3,
        }
    }
}
