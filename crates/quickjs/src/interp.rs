//! Bytecode interpreter (mirrors quickjs's js_vm loop with OPxxx dispatch).

use crate::bytecode::{Const, FuncTemplate, Op};
use crate::error::JsResult;
use crate::realm::Context;
use crate::value::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

// ---------------------------------------------------------------------------
// Environments & bindings
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BindingKind {
    Var,
    Let,
    Const,
}

#[derive(Clone)]
pub struct Binding {
    pub value: Value,
    pub kind: BindingKind,
    pub initialized: bool,
    /// true for imported live bindings (value is a ModuleBinding ref)
    pub indirect: bool,
}

pub struct Env {
    pub vars: RefCell<crate::value::FxHashMap<String, Binding>>,
    pub parent: Option<Rc<Env>>,
}

impl Env {
    pub fn new(parent: Option<Rc<Env>>) -> Env {
        Env {
            vars: RefCell::new(crate::value::FxHashMap::default()),
            parent,
        }
    }

    pub fn get_simple(&self, name: &str) -> Option<Value> {
        self.vars
            .borrow()
            .get(name)
            .filter(|b| b.initialized)
            .map(|b| b.value.clone())
    }
}

/// Exotic object representing an imported live binding.
pub fn make_binding_ref(env: Rc<Env>, name: String) -> Obj {
    Obj::new(Object {
        class: ClassTag::Object,
        prototype: None,
        props: PropMap::new(),
        slots: Slots::ModuleBinding(RefCell::new((env, name))),
        extensible: false,
        marked: false,
    })
}

/// Ref to a star-re-exported name: resolved via the module registry at
/// access time (the env slot carries the MODULE NAME in place of the env's
/// first field being None — encoded as (None-env, "module:name")).
pub fn make_indirect_export_ref(module: String, name: String) -> Obj {
    Obj::new(Object {
        class: ClassTag::Object,
        prototype: None,
        props: PropMap::new(),
        slots: Slots::ModuleBinding(RefCell::new((Rc::new(Env::new(None)), format!("::indirect:{}/{}", module, name)))),
        extensible: false,
        marked: false,
    })
}

pub fn is_binding_ref(v: &Value) -> Option<(Rc<Env>, String)> {
    if let Value::Object(o) = v {
        if let Slots::ModuleBinding(cell) = &o.borrow().slots {
            let (env, name) = cell.borrow().clone();
            return Some((env, name));
        }
    }
    None
}

pub fn env_find(env: &Rc<Env>, name: &str) -> Option<(Rc<Env>, Binding)> {
    let mut cur = Some(env.clone());
    while let Some(e) = cur {
        if let Some(b) = e.vars.borrow().get(name).cloned() {
            return Some((e.clone(), b));
        }
        let p = e.parent.clone();
        cur = p;
    }
    None
}

pub fn env_get(ctx: &mut Context, env: &Rc<Env>, name: &str) -> JsResult<Value> {
    match env_find(env, name) {
        Some((_e, b)) => {
            if !b.initialized {
                return Err(ctx.reference_error(&format!(
                    "Cannot access '{}' before initialization",
                    name
                )));
            }
            if b.indirect {
                resolve_binding_value(ctx, b.value.clone())
            } else {
                Ok(b.value)
            }
        }
        None => global_get(ctx, name),
    }
}

fn resolve_binding_value(ctx: &mut Context, v: Value) -> JsResult<Value> {
    if let Some((env, name)) = is_binding_ref(&v) {
        if let Some(rest) = name.strip_prefix("::indirect:") {
            // "module/name"
            let (module, remote) = rest.rsplit_once('/').unwrap();
            return ctx.get_module_export(module, remote);
        }
        env_get(ctx, &env, &name)
    } else {
        Ok(v)
    }
}

pub fn global_get(ctx: &mut Context, name: &str) -> JsResult<Value> {
    match name {
        "undefined" => return Ok(Value::Undefined),
        "globalThis" => return Ok(Value::Object(ctx.global.clone())),
        _ => {}
    }
    let key = PropKey::from_str(name);
    let g = ctx.global.clone();
    crate::ops::get_prop(ctx, &g, &key)
}

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct TryEntry {
    pub catch_pc: usize,
    pub stack_len: usize,
    pub env_depth: usize,
    pub iter_len: usize,
    pub args_len: usize,
}

#[derive(Clone)]
pub struct Frame {
    pub code: Rc<FuncTemplate>,
    pub env: Rc<Env>,
    pub this: Value,
    pub stack: Vec<Value>,
    /// function-local variable slots (vars/params not captured by closures)
    pub locals: Vec<Value>,
    pub pc: usize,
    pub args: Vec<Value>,
    pub args_stack: Vec<Vec<Value>>,
    pub try_stack: Vec<TryEntry>,
    pub open_iters: Vec<Value>,
    pub env_depth: usize,
    pub home_obj: Option<Obj>,
    pub new_target: Value,
    pub closure_obj: Option<Obj>,
    pub super_called: bool,
    pub fields_inited: bool,
    pub async_promise: Option<Obj>,
    pub is_module_body: bool,
    pub module_name: Option<String>,
    /// for construct(): where to deliver the resulting instance
    pub result_cell: Option<Rc<RefCell<Value>>>,
}

pub fn make_frame(
    code: Rc<FuncTemplate>,
    env: Rc<Env>,
    arrow_this: Option<Value>,
    home: Option<Obj>,
    this: Value,
    args: Vec<Value>,
    closure_obj: Option<Value>,
) -> Frame {
    let closure_obj = closure_obj.and_then(|v| v.as_object());
    Frame {
        code: code.clone(),
        env,
        this: arrow_this.unwrap_or(this),
        stack: Vec::with_capacity(16),
        locals: vec![Value::Undefined; code.n_slots as usize],
        pc: 0,
        args,
        args_stack: Vec::new(),
        try_stack: Vec::new(),
        open_iters: Vec::new(),
        env_depth: 0,
        home_obj: home,
        new_target: Value::Undefined,
        closure_obj,
        super_called: false,
        fields_inited: false,
        async_promise: None,
        is_module_body: false,
        module_name: None,
        result_cell: None,
    }
}

pub fn make_fn_obj(
    ctx: &Context,
    code: Rc<FuncTemplate>,
    env: Rc<Env>,
    arrow_this: Option<Value>,
    home: Option<Obj>,
) -> Value {
    let obj = Obj::ordinary(Some(ctx.intrinsics.function_proto.clone()), ClassTag::Function);
    // 普通函数应有自身 prototype 属性（对齐 QuickJS 的 JSFunctionBytecode.has_prototype）。
    // 箭头函数、generator、async 函数按规范不带 prototype。
    // 用 FuncTemplate.is_arrow（编译器权威字段），不用 arrow_this（闭包值可能为空）。
    if !code.is_arrow && !code.is_generator && !code.is_async {
        let proto_obj = Obj::ordinary(Some(ctx.intrinsics.object_proto.clone()), ClassTag::Object);
        obj.borrow_mut().props.set(
            PropKey::from_str("prototype"),
            Prop::data(Value::Object(proto_obj), true, false, false),
        );
    }
    obj.borrow_mut().slots = Slots::Function(FunctionData {
        name: JsString::from_str(&code.name),
        length: code.params.len() as u32,
        kind: FunctionKind::Scripted(ScriptedData {
            code,
            env,
            arrow_this,
            home_obj: home,
        }),
    });
    Value::Object(obj)
}

// ---------------------------------------------------------------------------
// Run results & the interpreter loop
// ---------------------------------------------------------------------------

pub enum RunResult {
    Completed(Value),
    Thrown(Value),
    Yielded(Value),
    Awaited(Value),
}

enum Action {
    None,
    Call { fval: Value, this: Value, args: Vec<Value> },
    Construct { fval: Value, args: Vec<Value> },
    Return(Value),
    Yield(Value),
    Await(Value),
    Throw(Value),
}

/// Run frames until completion / suspension. On Yielded/Awaited the
/// suspended frame remains on `frames` for the caller to save.
pub fn run(ctx: &mut Context, frames: &mut Vec<Frame>) -> RunResult {
    loop {
        if frames.is_empty() {
            return RunResult::Completed(Value::Undefined);
        }
        let op = {
            let frame = frames.last_mut().expect("frame");
            if frame.pc >= frame.code.code.len() {
                Op::ReturnUndef
            } else {
                let op = frame.code.code[frame.pc].clone();
                frame.pc += 1;
                op
            }
        };
        if frames.len() > 10_000 {
            let e = ctx.range_error("Maximum call stack size exceeded");
            if start_throw(ctx, frames, e).is_some() {
                return RunResult::Thrown(Value::Undefined);
            }
            continue;
        }
        let action = {
            let frame = frames.last_mut().expect("frame");
            dispatch(ctx, frame, op)
        };
        match action {
            Action::None => {}
            Action::Throw(v) => {
                if let Some(rv) = start_throw(ctx, frames, v) {
                    return rv;
                }
            }
            Action::Return(v) => {
                let frame = frames.pop().expect("frame");
                let mut v = v;
                let derived = frame
                    .code
                    .class_info
                    .borrow()
                    .as_ref()
                    .map(|c| c.has_extends)
                    .unwrap_or(false);
                if frame.code.is_class_ctor && derived && v.is_nullish() {
                    v = frame.this.clone();
                }
                if let Some(cell) = &frame.result_cell {
                    let final_v = if matches!(v, Value::Object(_)) {
                        v.clone()
                    } else {
                        frame.this.clone()
                    };
                    *cell.borrow_mut() = final_v.clone();
                    v = final_v;
                }
                for it in frame.open_iters.iter().rev() {
                    if let Value::Object(o) = it {
                        let _ = crate::ops::iterator_close(ctx, o);
                    }
                }
                if frames.is_empty() {
                    return RunResult::Completed(v);
                }
                frames.last_mut().expect("caller").stack.push(v);
            }
            Action::Call { fval, this, args } => match call_dispatch(ctx, frames, fval, this, args) {
                Ok(Some(v)) => {
                    frames.last_mut().expect("caller").stack.push(v);
                }
                Ok(None) => {}
                Err(e) => {
                    if let Some(rv) = start_throw(ctx, frames, e) {
                        return rv;
                    }
                }
            },
            Action::Construct { fval, args } => match call_construct(ctx, frames, fval, args) {
                Ok(Some(v)) => {
                    frames.last_mut().expect("caller").stack.push(v);
                }
                Ok(None) => {}
                Err(e) => {
                    if let Some(rv) = start_throw(ctx, frames, e) {
                        return rv;
                    }
                }
            },
            Action::Yield(v) => return RunResult::Yielded(v),
            Action::Await(v) => return RunResult::Awaited(v),
        }
    }
}

fn call_dispatch(
    ctx: &mut Context,
    frames: &mut Vec<Frame>,
    fval: Value,
    this: Value,
    args: Vec<Value>,
) -> JsResult<Option<Value>> {
    let obj = match &fval {
        Value::Object(o) if o.borrow().class == ClassTag::Function => o.clone(),
        _ => return Err(ctx.type_error("not a function")),
    };
    let kind_tag = {
        let b = obj.borrow();
        match &b.slots {
            Slots::Function(fd) => match &fd.kind {
                FunctionKind::Native(_) => 0,
                FunctionKind::Scripted(_) => 1,
                FunctionKind::Bound { .. } => 2,
            },
            _ => 3,
        }
    };
    if kind_tag == 2 {
        let (target, bthis, bargs) = match &obj.borrow().slots {
            Slots::Function(FunctionData { kind: FunctionKind::Bound { target, this, args }, .. }) => {
                (target.clone(), this.clone(), args.clone())
            }
            _ => unreachable!(),
        };
        let mut all = bargs;
        all.extend(args);
        return call_dispatch(ctx, frames, target, bthis, all);
    }
    if kind_tag == 0 {
        let nf = match &obj.borrow().slots {
            Slots::Function(fd) => match &fd.kind {
                FunctionKind::Native(nf) => nf.clone(),
                _ => unreachable!(),
            },
            _ => unreachable!(),
        };
        return nf(ctx, this, args).map(Some);
    }
    if kind_tag != 1 {
        return Err(ctx.type_error("not a function"));
    }
    let (code, env, arrow_this, home) = {
        let b = obj.borrow();
        match &b.slots {
            Slots::Function(fd) => match &fd.kind {
                FunctionKind::Scripted(sd) => {
                    (sd.code.clone(), sd.env.clone(), sd.arrow_this.clone(), sd.home_obj.clone())
                }
                _ => unreachable!(),
            },
            _ => unreachable!(),
        }
    };
    if code.is_generator {
        let gen = Obj::ordinary(
            Some(ctx.intrinsics.generator_proto.clone()),
            ClassTag::Generator,
        );
        let call_env = Rc::new(Env::new(Some(env)));
        let frame = make_frame(
            code.clone(),
            call_env,
            arrow_this,
            home,
            this,
            args,
            Some(Value::Object(obj.clone())),
        );
        gen.borrow_mut().slots = Slots::Generator(RefCell::new(GeneratorData {
            state: GeneratorState::SuspendedStart,
            initial_frame: Some(frame),
        }));
        Ok(Some(Value::Object(gen)))
    } else if code.is_async {
        let promise = crate::builtins::promise::new_promise(ctx);
        let call_env = Rc::new(Env::new(Some(env)));
        let mut frame = make_frame(
            code.clone(),
            call_env,
            arrow_this,
            home,
            this,
            args,
            Some(Value::Object(obj.clone())),
        );
        frame.async_promise = Some(promise.clone());
        let p = crate::builtins::promise::drive_async(ctx, frame, promise)?;
        Ok(Some(p))
    } else {
        let call_env = Rc::new(Env::new(Some(env)));
        let mut frame = make_frame(
            code.clone(),
            call_env,
            arrow_this,
            home,
            this,
            args,
            Some(Value::Object(obj.clone())),
        );
        if code.is_class_ctor {
            frame.home_obj = Some(obj.clone());
            frame.new_target = fval.clone();
        }
        frames.push(frame);
        Ok(None)
    }
}

fn call_construct(
    ctx: &mut Context,
    frames: &mut Vec<Frame>,
    fval: Value,
    args: Vec<Value>,
) -> JsResult<Option<Value>> {
    let obj = match &fval {
        Value::Object(o) if o.borrow().class == ClassTag::Function => o.clone(),
        _ => return Err(ctx.type_error("not a constructor")),
    };
    let kind_tag = {
        let b = obj.borrow();
        match &b.slots {
            Slots::Function(fd) => match &fd.kind {
                FunctionKind::Native(_) => 0,
                FunctionKind::Scripted(_) => 1,
                _ => 3,
            },
            _ => 3,
        }
    };
    if kind_tag == 0 {
        let nf = match &obj.borrow().slots {
            Slots::Function(fd) => match &fd.kind {
                FunctionKind::Native(nf) => nf.clone(),
                _ => unreachable!(),
            },
            _ => unreachable!(),
        };
        return nf(ctx, Value::Undefined, args).map(Some);
    }
    if kind_tag != 1 {
        return Err(ctx.type_error("not a constructor"));
    }
    let (code, env, _at, home) = {
        let b = obj.borrow();
        match &b.slots {
            Slots::Function(fd) => match &fd.kind {
                FunctionKind::Scripted(sd) => {
                    (sd.code.clone(), sd.env.clone(), sd.arrow_this.clone(), sd.home_obj.clone())
                }
                _ => unreachable!(),
            },
            _ => unreachable!(),
        }
    };
    let derived = code
        .class_info
        .borrow()
        .as_ref()
        .map(|c| c.has_extends)
        .unwrap_or(false);
    let this_val = if derived {
        Value::Undefined
    } else {
        let proto_v = crate::ops::get_prop(ctx, &obj, &PropKey::from_str("prototype"))?;
        let proto = match proto_v {
            Value::Object(p) => Some(p),
            _ => Some(ctx.intrinsics.object_proto.clone()),
        };
        Value::Object(Obj::ordinary(proto, ClassTag::Object))
    };
    let cell = Rc::new(RefCell::new(this_val.clone()));
    let call_env = Rc::new(Env::new(Some(env)));
    let mut frame = make_frame(
        code,
        call_env,
        None,
        home,
        this_val,
        args,
        Some(Value::Object(obj.clone())),
    );
    frame.home_obj = Some(obj.clone());
    frame.new_target = fval.clone();
    frame.result_cell = Some(cell.clone());
    frames.push(frame);
    Ok(None)
}

/// `new f(...)` for embedders (separate VM run).
pub fn construct(
    ctx: &mut Context,
    fval: Value,
    args: Vec<Value>,
    new_target: Value,
) -> JsResult<Value> {
    // reuse call_construct inside a fresh run when scripted
    let obj = match &fval {
        Value::Object(o) if o.borrow().class == ClassTag::Function => o.clone(),
        _ => return Err(ctx.type_error("not a constructor")),
    };
    let is_native = matches!(
        &obj.borrow().slots,
        Slots::Function(FunctionData { kind: FunctionKind::Native(_), .. })
    );
    if is_native {
        let nf = match &obj.borrow().slots {
            Slots::Function(fd) => match &fd.kind {
                FunctionKind::Native(nf) => nf.clone(),
                _ => unreachable!(),
            },
            _ => unreachable!(),
        };
        return nf(ctx, Value::Undefined, args);
    }
    let (code, env, _at, home) = {
        let b = obj.borrow();
        match &b.slots {
            Slots::Function(fd) => match &fd.kind {
                FunctionKind::Scripted(sd) => {
                    (sd.code.clone(), sd.env.clone(), sd.arrow_this.clone(), sd.home_obj.clone())
                }
                _ => unreachable!(),
            },
            _ => unreachable!(),
        }
    };
    let derived = code
        .class_info
        .borrow()
        .as_ref()
        .map(|c| c.has_extends)
        .unwrap_or(false);
    let this_val = if derived {
        Value::Undefined
    } else {
        let proto_v = crate::ops::get_prop(ctx, &obj, &PropKey::from_str("prototype"))?;
        let proto = match proto_v {
            Value::Object(p) => Some(p),
            _ => Some(ctx.intrinsics.object_proto.clone()),
        };
        Value::Object(Obj::ordinary(proto, ClassTag::Object))
    };
    let cell = Rc::new(RefCell::new(this_val.clone()));
    let call_env = Rc::new(Env::new(Some(env)));
    let mut frame = make_frame(
        code,
        call_env,
        None,
        home,
        this_val,
        args,
        Some(Value::Object(obj.clone())),
    );
    frame.home_obj = Some(obj.clone());
    frame.new_target = new_target;
    frame.result_cell = Some(cell.clone());
    let mut frames = Vec::new();
    frames.push(frame);
    match run(ctx, &mut frames) {
        RunResult::Completed(_) | RunResult::Thrown(_) => {}
        _ => return Err(ctx.type_error("unexpected suspension in constructor")),
    }
    let v = cell.borrow().clone();
    if matches!(v, Value::Object(_)) {
        Ok(v)
    } else {
        Err(ctx.type_error("constructor returned non-object"))
    }
}

// ---------------------------------------------------------------------------
// Variable access
// ---------------------------------------------------------------------------

fn get_var(ctx: &mut Context, frame: &Frame, name_idx: u32) -> JsResult<Value> {
    let name = &frame.code.names[name_idx as usize];
    match env_find(&frame.env, name) {
        Some((_e, b)) => {
            if !b.initialized {
                return Err(ctx.reference_error(&format!(
                    "Cannot access '{}' before initialization",
                    name
                )));
            }
            if b.indirect {
                resolve_binding_value(ctx, b.value.clone())
            } else {
                Ok(b.value)
            }
        }
        None => global_get(ctx, name),
    }
}

pub fn put_named(ctx: &mut Context, env: &Rc<Env>, name: &str, value: Value) -> JsResult<()> {
    match env_find(env, name) {
        Some((e, b)) => {
            if !b.initialized {
                return Err(ctx.reference_error(&format!(
                    "Cannot access '{}' before initialization",
                    name
                )));
            }
            if b.kind == BindingKind::Const || is_binding_ref(&b.value).is_some() {
                if is_binding_ref(&b.value).is_some() {
                    return Ok(()); // imported bindings are read-only
                }
                return Err(ctx.type_error("Assignment to constant variable."));
            }
            e.vars.borrow_mut().get_mut(name).expect("found").value = value;
            Ok(())
        }
        None => {
            let g = ctx.global.clone();
            crate::ops::define_value_prop(
                ctx,
                &g,
                PropKey::from_str(name),
                value,
                true,
                true,
                true,
            )
        }
    }
}

fn typeof_var(ctx: &mut Context, frame: &Frame, name_idx: u32) -> JsResult<Value> {
    let name = &frame.code.names[name_idx as usize];
    match env_find(&frame.env, name) {
        Some((_e, b)) => {
            if !b.initialized {
                return Err(ctx.reference_error(&format!(
                    "Cannot access '{}' before initialization",
                    name
                )));
            }
            let v = resolve_binding_value(ctx, b.value.clone())?;
            Ok(Value::str(v.type_of()))
        }
        None => {
            let key = PropKey::from_str(name);
            let g = ctx.global.clone();
            let v = crate::ops::get_prop(ctx, &g, &key)?;
            if v.is_undefined() && !crate::ops::has_prop(ctx, &g, &key)? {
                Ok(Value::str("undefined"))
            } else {
                Ok(Value::str(v.type_of()))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Array helpers
// ---------------------------------------------------------------------------

fn array_push(ctx: &mut Context, arr: &Obj, v: Value) {
    let mut b = arr.borrow_mut();
    if let Slots::ArrayElements(dense) = &b.slots {
        let mut d = dense.borrow_mut();
        d.push(Some(v));
        let len = d.len();
        drop(d);
        b.props.set(
            PropKey::from_str("length"),
            Prop::data(Value::int(len as i64), true, false, false),
        );
        return;
    }
    drop(b);
    let len_v = crate::ops::get_prop(ctx, arr, &PropKey::from_str("length")).unwrap_or(Value::int(0));
    let len = len_v.as_number().unwrap_or(0.0) as u32;
    arr.borrow_mut().props.set(
        PropKey::Str(JsString::from_str(&len.to_string())),
        Prop::data(v, true, true, true),
    );
    arr.borrow_mut().props.set(
        PropKey::from_str("length"),
        Prop::data(Value::int((len + 1) as i64), true, false, false),
    );
}

fn array_hole(ctx: &mut Context, arr: &Obj) {
    let mut b = arr.borrow_mut();
    if let Slots::ArrayElements(dense) = &b.slots {
        let mut d = dense.borrow_mut();
        d.push(None);
        let len = d.len();
        drop(d);
        b.props.set(
            PropKey::from_str("length"),
            Prop::data(Value::int(len as i64), true, false, false),
        );
    }
}

fn array_set_idx(ctx: &mut Context, arr: &Obj, idx: u32, v: Value) {
    let mut b = arr.borrow_mut();
    if let Slots::ArrayElements(dense) = &b.slots {
        let mut d = dense.borrow_mut();
        if idx < 100000 {
            if (idx as usize) < d.len() {
                d[idx as usize] = Some(v);
            } else {
                while d.len() < idx as usize {
                    d.push(None);
                }
                d.push(Some(v));
            }
            let len = d.len();
            drop(d);
            b.props.set(
                PropKey::from_str("length"),
                Prop::data(Value::int(len as i64), true, false, false),
            );
            return;
        }
    }
    drop(b);
    arr.borrow_mut().props.set(
        PropKey::Str(JsString::from_str(&idx.to_string())),
        Prop::data(v, true, true, true),
    );
}

// ---------------------------------------------------------------------------
// Dispatch — one opcode
// ---------------------------------------------------------------------------

macro_rules! pop {
    ($frame:expr) => {
        $frame.stack.pop().expect("stack underflow")
    };
}

macro_rules! to_num {
    ($ctx:expr, $v:expr) => {
        match crate::ops::to_number($ctx, $v) {
            Ok(n) => n,
            Err(e) => return Action::Throw(e),
        }
    };
}

macro_rules! bin_num {
    ($ctx:expr, $frame:expr, $f:expr) => {{
        let b = pop!($frame);
        let a = pop!($frame);
        let na = to_num!($ctx, a);
        let nb = to_num!($ctx, b);
        $frame.stack.push(Value::Number($f(na, nb)));
    }};
}

fn dispatch(ctx: &mut Context, frame: &mut Frame, op: Op) -> Action {
    match op {
        Op::Nop => {}
        Op::PushUndefined => frame.stack.push(Value::Undefined),
        Op::PushNull => frame.stack.push(Value::Null),
        Op::PushTrue => frame.stack.push(Value::Bool(true)),
        Op::PushFalse => frame.stack.push(Value::Bool(false)),
        Op::PushConst(i) => {
            let v = match &frame.code.consts[i as usize] {
                Const::Val(v) => v.clone(),
                _ => Value::Undefined,
            };
            frame.stack.push(v);
        }
        Op::PushThis => {
            let derived = frame
                .code
                .class_info
                .borrow()
                .as_ref()
                .map(|c| c.has_extends)
                .unwrap_or(false);
            if frame.code.is_class_ctor && derived && !frame.super_called {
                return Action::Throw(ctx.reference_error(
                    "Must call super constructor before using 'this' in derived class constructor",
                ));
            }
            frame.stack.push(frame.this.clone());
        }
        Op::PushNewTarget => frame.stack.push(frame.new_target.clone()),
        Op::Dup => {
            let v = frame.stack.last().expect("stack").clone();
            frame.stack.push(v);
        }
        Op::Dup2 => {
            let n = frame.stack.len();
            let a = frame.stack[n - 2].clone();
            let b = frame.stack[n - 1].clone();
            frame.stack.push(a);
            frame.stack.push(b);
        }
        Op::Swap => {
            let n = frame.stack.len();
            frame.stack.swap(n - 1, n - 2);
        }
        Op::Pop => {
            // for...of 的 break 路径跳到循环出口后，栈上可能没有值可 Pop
            // （正常路径有 value，break 路径没有）。栈空时 no-op，避免 underflow panic。
            frame.stack.pop();
        }
        Op::GetVar(i) => match get_var(ctx, frame, i) {
            Ok(v) => frame.stack.push(v),
            Err(e) => return Action::Throw(e),
        },
        Op::PutVar(i) => {
            let v = pop!(frame);
            let name = frame.code.names[i as usize].clone();
            if let Err(e) = put_named(ctx, &frame.env, &name, v) {
                return Action::Throw(e);
            }
        }
        Op::PutVarOuter(i) => {
            let v = pop!(frame);
            let name = frame.code.names[i as usize].clone();
            let parent = frame.env.parent.clone();
            let target_env = parent.unwrap_or_else(|| frame.env.clone());
            if let Err(e) = put_named(ctx, &target_env, &name, v) {
                return Action::Throw(e);
            }
        }
        Op::DefVar(i) => {
            let name = frame.code.names[i as usize].clone();
            frame.env.vars.borrow_mut().entry(name).or_insert(Binding {
                value: Value::Undefined,
                kind: BindingKind::Var,
                initialized: true,
                indirect: false,
            });
        }
        Op::DefLet(i) => {
            let name = frame.code.names[i as usize].clone();
            frame.env.vars.borrow_mut().insert(
                name,
                Binding {
                    value: Value::Undefined,
                    kind: BindingKind::Let,
                    initialized: false,
                    indirect: false,
                },
            );
        }
        Op::DefVarGlobal(i) => {
            let name = frame.code.names[i as usize].clone();
            let g = ctx.global.clone();
            if !g.borrow().props.contains(&PropKey::from_str(&name)) {
                g.borrow_mut().props.set(
                    PropKey::from_str(&name),
                    Prop::data(Value::Undefined, true, true, true),
                );
            }
        }
        Op::InitBinding(i) => {
            let v = pop!(frame);
            let name = frame.code.names[i as usize].clone();
            let mut vars = frame.env.vars.borrow_mut();
            match vars.get_mut(&name) {
                Some(b) => {
                    b.value = v;
                    b.initialized = true;
                }
                None => {
                    vars.insert(
                        name,
                        Binding {
                            value: v,
                            kind: BindingKind::Var,
                            initialized: true,
                        indirect: false,
                        },
                    );
                }
            }
        }
        Op::Closure(i) | Op::ClosureNamed(i) => {
            let code = match &frame.code.consts[i as usize] {
                Const::Func(t) => t.clone(),
                _ => unreachable!(),
            };
            // arrows capture `this` at creation; normal functions get it at call
            let captured_this = if code.is_arrow {
                Some(frame.this.clone())
            } else {
                None
            };
            let fn_obj = make_fn_obj(
                ctx,
                code.clone(),
                frame.env.clone(),
                captured_this,
                frame.home_obj.clone(),
            );
            if matches!(op, Op::ClosureNamed(_)) {
                let scope = Rc::new(Env::new(Some(frame.env.clone())));
                scope.vars.borrow_mut().insert(
                    code.name.clone(),
                    Binding {
                        value: fn_obj.clone(),
                        kind: BindingKind::Const,
                        initialized: true,
                    indirect: false,
                    },
                );
                if let Value::Object(o) = &fn_obj {
                    if let Slots::Function(fd) = &mut o.borrow_mut().slots {
                        if let FunctionKind::Scripted(sd) = &mut fd.kind {
                            sd.env = scope;
                        }
                    }
                }
            }
            frame.stack.push(fn_obj);
        }
        Op::Arguments => {
            let args = frame.args.clone();
            let callee = frame.closure_obj.clone();
            let arg_obj = Obj::ordinary(
                Some(ctx.intrinsics.object_proto.clone()),
                ClassTag::Arguments,
            );
            {
                let mut b = arg_obj.borrow_mut();
                for (i, a) in args.iter().enumerate() {
                    b.props.set(
                        PropKey::Str(JsString::from_str(&i.to_string())),
                        Prop::data(a.clone(), true, true, true),
                    );
                }
                b.props.set(
                    PropKey::from_str("length"),
                    Prop::data(Value::int(args.len() as i64), true, false, true),
                );
                if let Some(c) = &callee {
                    b.props.set(
                        PropKey::from_str("callee"),
                        Prop::data(Value::Object(c.clone()), true, false, true),
                    );
                }
            }
            let v = Value::Object(arg_obj);
            frame
                .env
                .vars
                .borrow_mut()
                .entry("arguments".to_string())
                .or_insert(Binding {
                    value: v.clone(),
                    kind: BindingKind::Var,
                    initialized: true,
                    indirect: false,
                });
            frame.stack.push(v);
        }
        Op::GetArg(i) => {
            let v = frame.args.get(i as usize).cloned().unwrap_or(Value::Undefined);
            frame.stack.push(v);
        }
        Op::GetRestArgs(i) => {
            let rest: Vec<Value> = frame.args.iter().skip(i as usize).cloned().collect();
            let arr = ctx.new_array(rest);
            frame.stack.push(Value::Object(arr));
        }
        Op::PushScope => {
            let child = Rc::new(Env::new(Some(frame.env.clone())));
            frame.env = child;
            frame.env_depth += 1;
        }
        Op::PopScope => {
            if let Some(p) = frame.env.parent.clone() {
                frame.env = p;
            }
            frame.env_depth = frame.env_depth.saturating_sub(1);
        }
        Op::CatchBind(i) => {
            let exc = pop!(frame);
            let name = frame.code.names[i as usize].clone();
            frame.env.vars.borrow_mut().insert(
                name,
                Binding {
                    value: exc,
                    kind: BindingKind::Let,
                    initialized: true,
                    indirect: false,
                },
            );
        }

        // -- property access --
        Op::GetProp(i) => {
            let base = pop!(frame);
            let key = frame.code.keys[i as usize].clone();
            match crate::ops::get_value(ctx, base, key) {
                Ok(v) => frame.stack.push(v),
                Err(e) => return Action::Throw(e),
            }
        }
        Op::GetPropOpt(i) => {
            let base = pop!(frame);
            if base.is_nullish() {
                frame.stack.push(Value::Undefined);
            } else {
                let key = frame.code.keys[i as usize].clone();
                match crate::ops::get_value(ctx, base, key) {
                    Ok(v) => frame.stack.push(v),
                    Err(e) => return Action::Throw(e),
                }
            }
        }
        Op::PutPropRet(i) => {
            let value = pop!(frame);
            let base = pop!(frame);
            let key = frame.code.keys[i as usize].clone();
            if let Err(e) = crate::ops::set_value(ctx, base, key, value.clone()) {
                return Action::Throw(e);
            }
            frame.stack.push(value);
        }
        Op::GetElem => {
            let key_v = pop!(frame);
            let base = pop!(frame);
            let key = match crate::ops::to_property_key(ctx, key_v) {
                Ok(k) => k,
                Err(e) => return Action::Throw(e),
            };
            match crate::ops::get_value(ctx, base, key) {
                Ok(v) => frame.stack.push(v),
                Err(e) => return Action::Throw(e),
            }
        }
        Op::GetElemOpt => {
            let key_v = pop!(frame);
            let base = pop!(frame);
            if base.is_nullish() {
                frame.stack.push(Value::Undefined);
            } else {
                let key = match crate::ops::to_property_key(ctx, key_v) {
                    Ok(k) => k,
                    Err(e) => return Action::Throw(e),
                };
                match crate::ops::get_value(ctx, base, key) {
                    Ok(v) => frame.stack.push(v),
                    Err(e) => return Action::Throw(e),
                }
            }
        }
        Op::PutElemRet => {
            let value = pop!(frame);
            let key_v = pop!(frame);
            let base = pop!(frame);
            let key = match crate::ops::to_property_key(ctx, key_v) {
                Ok(k) => k,
                Err(e) => return Action::Throw(e),
            };
            if let Err(e) = crate::ops::set_value(ctx, base, key, value.clone()) {
                return Action::Throw(e);
            }
            frame.stack.push(value);
        }
        Op::DeleteProp(i) => {
            let base = pop!(frame);
            let key = frame.code.keys[i as usize].clone();
            match base {
                Value::Object(o) => match crate::ops::delete_prop(ctx, &o, &key) {
                    Ok(b) => frame.stack.push(Value::Bool(b)),
                    Err(e) => return Action::Throw(e),
                },
                other => match crate::ops::to_object(ctx, other) {
                    Ok(o) => match crate::ops::delete_prop(ctx, &o, &key) {
                        Ok(_) => frame.stack.push(Value::Bool(true)),
                        Err(e) => return Action::Throw(e),
                    },
                    Err(e) => return Action::Throw(e),
                },
            }
        }
        Op::DeleteElem => {
            let key_v = pop!(frame);
            let base = pop!(frame);
            let key = match crate::ops::to_property_key(ctx, key_v) {
                Ok(k) => k,
                Err(e) => return Action::Throw(e),
            };
            match base {
                Value::Object(o) => match crate::ops::delete_prop(ctx, &o, &key) {
                    Ok(b) => frame.stack.push(Value::Bool(b)),
                    Err(e) => return Action::Throw(e),
                },
                _ => frame.stack.push(Value::Bool(true)),
            }
        }
        Op::DeleteVar(i) => {
            let name = &frame.code.names[i as usize];
            if env_find(&frame.env, name).is_some() {
                frame.stack.push(Value::Bool(false));
            } else {
                let g = ctx.global.clone();
                match crate::ops::delete_prop(ctx, &g, &PropKey::from_str(name)) {
                    Ok(b) => frame.stack.push(Value::Bool(b)),
                    Err(e) => return Action::Throw(e),
                }
            }
        }

        // -- super --
        Op::GetSuperProp(i) => {
            let home = frame.home_obj.clone();
            let proto = match home.and_then(|h| h.borrow().prototype.clone()) {
                Some(p) => p,
                None => return Action::Throw(ctx.type_error("super with no home object")),
            };
            let key = frame.code.keys[i as usize].clone();
            match crate::ops::get_prop(ctx, &proto, &key) {
                Ok(v) => frame.stack.push(v),
                Err(e) => return Action::Throw(e),
            }
        }
        Op::PutSuperProp(i) => {
            let value = pop!(frame);
            let home = frame.home_obj.clone();
            let proto = match home.and_then(|h| h.borrow().prototype.clone()) {
                Some(p) => p,
                None => return Action::Throw(ctx.type_error("super with no home object")),
            };
            let key = frame.code.keys[i as usize].clone();
            if let Err(e) = crate::ops::set_value(ctx, Value::Object(proto), key, value) {
                return Action::Throw(e);
            }
        }
        Op::SuperCall(argc) => {
            let args: Vec<Value> = frame.stack.split_off(frame.stack.len() - argc as usize);
            return super_call(ctx, frame, args);
        }
        Op::SuperCallArgs => {
            let args = frame.args_stack.pop().expect("args");
            return super_call(ctx, frame, args);
        }

        // -- inc/dec --
        Op::IncDecVar(i, inc, postfix) => {
            let name = frame.code.names[i as usize].clone();
            let old = match get_var(ctx, frame, i) {
                Ok(v) => v,
                Err(e) => return Action::Throw(e),
            };
            let n = to_num!(ctx, old);
            let new_v = Value::Number(if inc { n + 1.0 } else { n - 1.0 });
            if let Err(e) = put_named(ctx, &frame.env, &name, new_v.clone()) {
                return Action::Throw(e);
            }
            frame
                .stack
                .push(if postfix { Value::Number(n) } else { new_v });
        }
        Op::IncDecProp(i, inc, postfix) => {
            let base = pop!(frame);
            let key = frame.code.keys[i as usize].clone();
            let old = match crate::ops::get_value(ctx, base.clone(), key.clone()) {
                Ok(v) => v,
                Err(e) => return Action::Throw(e),
            };
            let n = to_num!(ctx, old);
            let new_v = Value::Number(if inc { n + 1.0 } else { n - 1.0 });
            if let Err(e) = crate::ops::set_value(ctx, base, key, new_v.clone()) {
                return Action::Throw(e);
            }
            frame
                .stack
                .push(if postfix { Value::Number(n) } else { new_v });
        }
        Op::IncDecElem(inc, postfix) => {
            let key_v = pop!(frame);
            let base = pop!(frame);
            let key = match crate::ops::to_property_key(ctx, key_v) {
                Ok(k) => k,
                Err(e) => return Action::Throw(e),
            };
            let old = match crate::ops::get_value(ctx, base.clone(), key.clone()) {
                Ok(v) => v,
                Err(e) => return Action::Throw(e),
            };
            let n = to_num!(ctx, old);
            let new_v = Value::Number(if inc { n + 1.0 } else { n - 1.0 });
            if let Err(e) = crate::ops::set_value(ctx, base, key, new_v.clone()) {
                return Action::Throw(e);
            }
            frame
                .stack
                .push(if postfix { Value::Number(n) } else { new_v });
        }

        // -- arithmetic --
        Op::Add => {
            let b = pop!(frame);
            let a = pop!(frame);
            match crate::ops::add(ctx, a, b) {
                Ok(v) => frame.stack.push(v),
                Err(e) => return Action::Throw(e),
            }
        }
        Op::Sub => bin_num!(ctx, frame, |a, b| a - b),
        Op::Mul => bin_num!(ctx, frame, |a, b| a * b),
        Op::Div => bin_num!(ctx, frame, |a, b| a / b),
        Op::Mod => bin_num!(ctx, frame, |a, b| a % b),
        Op::Pow => bin_num!(ctx, frame, |a: f64, b: f64| a.powf(b)),
        Op::Neg => {
            let a = pop!(frame);
            let n = to_num!(ctx, a);
            frame.stack.push(Value::Number(-n));
        }
        Op::Plus => {
            let a = pop!(frame);
            let n = to_num!(ctx, a);
            frame.stack.push(Value::Number(n));
        }
        Op::Not => {
            let a = pop!(frame);
            frame.stack.push(Value::Bool(!a.to_boolean()));
        }
        Op::BitNot => {
            let a = pop!(frame);
            let n = to_num!(ctx, a);
            frame
                .stack
                .push(Value::Number(!(crate::builtins::number::to_int32(n)) as f64));
        }
        Op::Shl => bin_num!(ctx, frame, |a, b| (crate::builtins::number::to_int32(a)
            << (crate::builtins::number::to_uint32(b) & 31)) as f64),
        Op::Shr => bin_num!(ctx, frame, |a, b| (crate::builtins::number::to_int32(a)
            >> (crate::builtins::number::to_uint32(b) & 31)) as f64),
        Op::UShr => bin_num!(ctx, frame, |a, b| (crate::builtins::number::to_uint32(a)
            >> (crate::builtins::number::to_uint32(b) & 31)) as f64),
        Op::BitAnd => bin_num!(ctx, frame, |a, b| (crate::builtins::number::to_int32(a)
            & crate::builtins::number::to_int32(b)) as f64),
        Op::BitOr => bin_num!(ctx, frame, |a, b| (crate::builtins::number::to_int32(a)
            | crate::builtins::number::to_int32(b)) as f64),
        Op::BitXor => bin_num!(ctx, frame, |a, b| (crate::builtins::number::to_int32(a)
            ^ crate::builtins::number::to_int32(b)) as f64),
        Op::Lt | Op::Gt | Op::Le | Op::Ge => {
            let b = pop!(frame);
            let a = pop!(frame);
            let opname = match op {
                Op::Lt => "<",
                Op::Gt => ">",
                Op::Le => "<=",
                _ => ">=",
            };
            match crate::ops::compare(ctx, a, b, opname) {
                Ok(v) => frame.stack.push(Value::Bool(v)),
                Err(e) => return Action::Throw(e),
            }
        }
        Op::Eq | Op::Ne => {
            let b = pop!(frame);
            let a = pop!(frame);
            match crate::ops::abstract_equals(ctx, a, b) {
                Ok(v) => frame
                    .stack
                    .push(Value::Bool(if matches!(op, Op::Eq) { v } else { !v })),
                Err(e) => return Action::Throw(e),
            }
        }
        Op::StrictEq | Op::StrictNe => {
            let b = pop!(frame);
            let a = pop!(frame);
            let eq = a.strict_equals(&b);
            frame
                .stack
                .push(Value::Bool(if matches!(op, Op::StrictEq) { eq } else { !eq }));
        }
        Op::In => {
            let b = pop!(frame);
            let a = pop!(frame);
            let key = match crate::ops::to_property_key(ctx, a) {
                Ok(k) => k,
                Err(e) => return Action::Throw(e),
            };
            match b {
                Value::Object(o) => match crate::ops::has_prop(ctx, &o, &key) {
                    Ok(v) => frame.stack.push(Value::Bool(v)),
                    Err(e) => return Action::Throw(e),
                },
                Value::String(s) => {
                    let idx = match &key {
                        PropKey::Str(k) => k.array_index(),
                        _ => None,
                    };
                    frame
                        .stack
                        .push(Value::Bool(idx.map_or(false, |i| (i as usize) < s.len())));
                }
                _ => return Action::Throw(ctx.type_error("Cannot use 'in' operator")),
            }
        }
        Op::InstanceOf => {
            let b = pop!(frame);
            let a = pop!(frame);
            match crate::ops::instance_of(ctx, a, b) {
                Ok(v) => frame.stack.push(Value::Bool(v)),
                Err(e) => return Action::Throw(e),
            }
        }
        Op::Typeof => {
            let a = pop!(frame);
            frame.stack.push(Value::str(a.type_of()));
        }
        Op::TypeofVar(i) => match typeof_var(ctx, frame, i) {
            Ok(v) => frame.stack.push(v),
            Err(e) => return Action::Throw(e),
        },
        Op::Void => {
            pop!(frame);
            frame.stack.push(Value::Undefined);
        }

        // -- jumps --
        Op::Jump(t) => frame.pc = t,
        Op::JumpIfFalse(t) => {
            let v = pop!(frame);
            if !v.to_boolean() {
                frame.pc = t;
            }
        }
        Op::JumpIfTrue(t) => {
            let v = pop!(frame);
            if v.to_boolean() {
                frame.pc = t;
            }
        }
        Op::JumpIfNotNullish(t) => {
            let v = pop!(frame);
            if !v.is_nullish() {
                frame.pc = t;
            }
        }
        Op::JumpIfNotUndefined(t) => {
            let v = pop!(frame);
            if !matches!(v, Value::Undefined) {
                frame.pc = t;
            }
        }

        // -- iterators --
        Op::GetIter => {
            let v = pop!(frame);
            match crate::ops::get_iterator(ctx, v, false) {
                Ok(o) => {
                    frame.open_iters.push(Value::Object(o.clone()));
                    frame.stack.push(Value::Object(o));
                }
                Err(e) => return Action::Throw(e),
            }
        }
        Op::GetAsyncIter => {
            let v = pop!(frame);
            match crate::ops::get_iterator(ctx, v, true) {
                Ok(o) => {
                    frame.open_iters.push(Value::Object(o.clone()));
                    frame.stack.push(Value::Object(o));
                }
                Err(e) => return Action::Throw(e),
            }
        }
        Op::IterNext(t) => {
            let iter = frame.stack.last().expect("iterator").clone();
            let iter_obj = match iter {
                Value::Object(o) => o,
                _ => return Action::Throw(ctx.type_error("not an iterator")),
            };
            // fast path: engine-internal iterators skip the
            // native-call/result-object round trip
            // 惰性数组迭代器需先判断（其内部会 borrow，不能在外层 borrow 未释放时调用）
            let is_array_iter = matches!(&iter_obj.borrow().slots, Slots::ArrayIter(_));
            let fast = if is_array_iter {
                match crate::builtins::array::lazy_array_iter_next(ctx, &iter_obj) {
                    Ok(pair) => Some(pair),
                    Err(e) => return Action::Throw(e),
                }
            } else {
                let b = iter_obj.borrow();
                match &b.slots {
                    Slots::InternalIter(cell) => {
                        let mut d = cell.borrow_mut();
                        let i = d.1;
                        if i >= d.0.len() {
                            Some((Value::Undefined, true))
                        } else {
                            d.1 += 1;
                            Some((d.0[i].clone(), false))
                        }
                    }
                    _ => None,
                }
            };
            if let Some((value, done)) = fast {
                frame.stack.push(value);
                if done {
                    frame.pc = t;
                }
                return Action::None;
            }
            let result = match crate::ops::iterator_next(ctx, &iter_obj, None) {
                Ok(r) => r,
                Err(e) => return Action::Throw(e),
            };
            let done = match crate::ops::iter_result_done(ctx, &result) {
                Ok(d) => d,
                Err(e) => return Action::Throw(e),
            };
            let value = match crate::ops::iter_result_value(ctx, &result) {
                Ok(v) => v,
                Err(e) => return Action::Throw(e),
            };
            frame.stack.push(value);
            if done {
                frame.pc = t;
            }
        }
        Op::IterEnd => {
            let _iter = pop!(frame);
            if let Some(i) = frame.open_iters.pop() {
                if let Value::Object(o) = &i {
                    let _ = crate::ops::iterator_close(ctx, o);
                }
            }
        }
        Op::IterRest => {
            let iter = pop!(frame);
            let iter_obj = match iter {
                Value::Object(o) => o,
                _ => return Action::Throw(ctx.type_error("not an iterator")),
            };
            let mut items = Vec::new();
            loop {
                let result = match crate::ops::iterator_next(ctx, &iter_obj, None) {
                    Ok(r) => r,
                    Err(e) => return Action::Throw(e),
                };
                let done = match crate::ops::iter_result_done(ctx, &result) {
                    Ok(d) => d,
                    Err(e) => return Action::Throw(e),
                };
                if done {
                    break;
                }
                let value = match crate::ops::iter_result_value(ctx, &result) {
                    Ok(v) => v,
                    Err(e) => return Action::Throw(e),
                };
                items.push(value);
            }
            let arr = ctx.new_array(items);
            frame.stack.push(Value::Object(arr));
        }
        Op::ForInKeys => {
            let v = pop!(frame);
            if v.is_nullish() {
                let empty = ctx.new_array(Vec::new());
                frame.stack.push(Value::Object(empty));
            } else if let Value::String(s) = &v {
                // for-in over a string enumerates its indices
                let mut items: Vec<Value> = Vec::with_capacity(s.len());
                for i in 0..s.len() {
                    items.push(Value::int(i as i64));
                }
                let arr = ctx.new_array(items);
                frame.stack.push(Value::Object(arr));
            } else {
                let obj = match crate::ops::to_object(ctx, v) {
                    Ok(o) => o,
                    Err(e) => return Action::Throw(e),
                };
                match crate::ops::for_in_keys(ctx, &obj) {
                    Ok(keys) => {
                        let items: Vec<Value> = keys
                            .into_iter()
                            .map(|k| Value::String(k.to_js_string()))
                            .collect();
                        let arr = ctx.new_array(items);
                        frame.stack.push(Value::Object(arr));
                    }
                    Err(e) => return Action::Throw(e),
                }
            }
        }

        // -- generators / async --
        Op::Yield => {
            let v = pop!(frame);
            return Action::Yield(v);
        }
        Op::Await => {
            let v = pop!(frame);
            return Action::Await(v);
        }

        // -- calls --
        Op::Call(argc) => {
            let args: Vec<Value> = frame.stack.split_off(frame.stack.len() - argc as usize);
            let f = pop!(frame);
            let this = if ctx.strict {
                Value::Undefined
            } else {
                Value::Object(ctx.global.clone())
            };
            return Action::Call { fval: f, this, args };
        }
        Op::CallMethod(argc) => {
            let args: Vec<Value> = frame.stack.split_off(frame.stack.len() - argc as usize);
            let f = pop!(frame);
            let this = pop!(frame);
            return Action::Call { fval: f, this, args };
        }
        Op::CallOpt(argc) => {
            let args: Vec<Value> = frame.stack.split_off(frame.stack.len() - argc as usize);
            let f = pop!(frame);
            if f.is_nullish() {
                frame.stack.push(Value::Undefined);
            } else {
                return Action::Call { fval: f, this: Value::Undefined, args };
            }
        }
        Op::CallMethodOpt(argc) => {
            let args: Vec<Value> = frame.stack.split_off(frame.stack.len() - argc as usize);
            let f = pop!(frame);
            let this = pop!(frame);
            if f.is_nullish() {
                frame.stack.push(Value::Undefined);
            } else {
                return Action::Call { fval: f, this, args };
            }
        }
        Op::CallArgs | Op::CallArgsOpt => {
            let optional = matches!(op, Op::CallArgsOpt);
            let args = frame.args_stack.pop().expect("args");
            let f = pop!(frame);
            if optional && f.is_nullish() {
                frame.stack.push(Value::Undefined);
            } else {
                let this = if ctx.strict {
                    Value::Undefined
                } else {
                    Value::Object(ctx.global.clone())
                };
                return Action::Call { fval: f, this, args };
            }
        }
        Op::CallMethodArgs | Op::CallMethodArgsOpt => {
            let optional = matches!(op, Op::CallMethodArgsOpt);
            let args = frame.args_stack.pop().expect("args");
            let f = pop!(frame);
            let this = pop!(frame);
            if optional && f.is_nullish() {
                frame.stack.push(Value::Undefined);
            } else {
                return Action::Call { fval: f, this, args };
            }
        }
        Op::New(argc) => {
            let args: Vec<Value> = frame.stack.split_off(frame.stack.len() - argc as usize);
            let f = pop!(frame);
            return Action::Construct { fval: f, args };
        }
        Op::NewArgs => {
            let args = frame.args_stack.pop().expect("args");
            let f = pop!(frame);
            return Action::Construct { fval: f, args };
        }
        Op::InitArgs => frame.args_stack.push(Vec::new()),
        Op::Arg => {
            let v = pop!(frame);
            frame.args_stack.last_mut().expect("args").push(v);
        }
        Op::ArgSpread => {
            let v = pop!(frame);
            let iter = match crate::ops::get_iterator(ctx, v, false) {
                Ok(i) => i,
                Err(e) => return Action::Throw(e),
            };
            let mut items = Vec::new();
            loop {
                let result = match crate::ops::iterator_next(ctx, &iter, None) {
                    Ok(r) => r,
                    Err(e) => return Action::Throw(e),
                };
                let done = match crate::ops::iter_result_done(ctx, &result) {
                    Ok(d) => d,
                    Err(e) => return Action::Throw(e),
                };
                if done {
                    break;
                }
                let value = match crate::ops::iter_result_value(ctx, &result) {
                    Ok(v) => v,
                    Err(e) => return Action::Throw(e),
                };
                items.push(value);
            }
            frame.args_stack.last_mut().expect("args").extend(items);
        }

        // -- arrays / objects --
        Op::NewArray => {
            let arr = ctx.new_array(Vec::new());
            frame.stack.push(Value::Object(arr));
        }
        Op::ArrayPush => {
            let v = pop!(frame);
            let arr = frame
                .stack
                .last()
                .expect("array")
                .as_object()
                .expect("array");
            array_push(ctx, &arr, v);
        }
        Op::ArrayPushSpread => {
            let v = pop!(frame);
            let arr = frame
                .stack
                .last()
                .expect("array")
                .as_object()
                .expect("array");
            let iter = match crate::ops::get_iterator(ctx, v, false) {
                Ok(i) => i,
                Err(e) => return Action::Throw(e),
            };
            loop {
                let result = match crate::ops::iterator_next(ctx, &iter, None) {
                    Ok(r) => r,
                    Err(e) => return Action::Throw(e),
                };
                let done = match crate::ops::iter_result_done(ctx, &result) {
                    Ok(d) => d,
                    Err(e) => return Action::Throw(e),
                };
                if done {
                    break;
                }
                let value = match crate::ops::iter_result_value(ctx, &result) {
                    Ok(v) => v,
                    Err(e) => return Action::Throw(e),
                };
                array_push(ctx, &arr, value);
            }
        }
        Op::ArrayHole => {
            let arr = frame
                .stack
                .last()
                .expect("array")
                .as_object()
                .expect("array");
            array_hole(ctx, &arr);
        }
        Op::ArraySetIdx(idx) => {
            let v = pop!(frame);
            let arr = frame
                .stack
                .last()
                .expect("array")
                .as_object()
                .expect("array");
            array_set_idx(ctx, &arr, idx, v);
        }
        Op::NewObject => {
            let o = ctx.new_object();
            frame.stack.push(Value::Object(o));
        }
        Op::SetPropByName(i) => {
            // pops the value only; the object literal stays on the stack
            let v = pop!(frame);
            let obj = frame.stack.last().expect("object literal").clone();
            if let Value::Object(o) = obj {
                let key = frame.code.keys[i as usize].clone();
                o.borrow_mut()
                    .props
                    .set(key, Prop::data(v, true, true, true));
            }
        }
        Op::SetPropComputed => {
            let v = pop!(frame);
            let key_v = pop!(frame);
            let obj = frame.stack.last().expect("object literal").clone();
            let key = match crate::ops::to_property_key(ctx, key_v) {
                Ok(k) => k,
                Err(e) => return Action::Throw(e),
            };
            if let Value::Object(o) = obj {
                o.borrow_mut().props.set(key, Prop::data(v, true, true, true));
            }
        }
        Op::SetPropGetter(i) => {
            let f = pop!(frame);
            let obj = frame.stack.last().expect("object literal").clone();
            if let Value::Object(o) = obj {
                let key = frame.code.keys[i as usize].clone();
                o.borrow_mut().props.set(
                    key,
                    Prop {
                        value: Value::Undefined,
                        get: Some(f),
                        set: None,
                        writable: false,
                        enumerable: true,
                        configurable: true,
                    },
                );
            }
        }
        Op::SetPropSetter(i) => {
            let f = pop!(frame);
            let obj = frame.stack.last().expect("object literal").clone();
            if let Value::Object(o) = obj {
                let key = frame.code.keys[i as usize].clone();
                o.borrow_mut().props.set(
                    key,
                    Prop {
                        value: Value::Undefined,
                        get: None,
                        set: Some(f),
                        writable: false,
                        enumerable: true,
                        configurable: true,
                    },
                );
            }
        }
        Op::ObjSpread => {
            let src = pop!(frame);
            let target = frame
                .stack
                .last()
                .expect("object")
                .as_object()
                .expect("object");
            let src_obj = match crate::ops::to_object(ctx, src) {
                Ok(o) => o,
                Err(e) => return Action::Throw(e),
            };
            let keys = match crate::ops::own_keys(ctx, &src_obj) {
                Ok(k) => k,
                Err(e) => return Action::Throw(e),
            };
            for k in keys {
                let enumerable = {
                    let b = src_obj.borrow();
                    b.props.get(&k).map(|p| p.enumerable).unwrap_or(false)
                };
                if !enumerable {
                    continue;
                }
                let v = match crate::ops::get_prop(ctx, &src_obj, &k) {
                    Ok(v) => v,
                    Err(e) => return Action::Throw(e),
                };
                target
                    .borrow_mut()
                    .props
                    .set(k, Prop::data(v, true, true, true));
            }
        }
        Op::ObjRest(keys) => {
            let src = pop!(frame);
            let src_obj = match crate::ops::to_object(ctx, src) {
                Ok(o) => o,
                Err(e) => return Action::Throw(e),
            };
            let rest = ctx.new_object();
            let own = match crate::ops::own_keys(ctx, &src_obj) {
                Ok(k) => k,
                Err(e) => return Action::Throw(e),
            };
            for k in own {
                if let PropKey::Str(s) = &k {
                    if keys.iter().any(|ks| ks == &s.to_string_lossy()) {
                        continue;
                    }
                }
                let enumerable = {
                    let b = src_obj.borrow();
                    b.props.get(&k).map(|p| p.enumerable).unwrap_or(false)
                };
                if !enumerable {
                    continue;
                }
                let v = match crate::ops::get_prop(ctx, &src_obj, &k) {
                    Ok(v) => v,
                    Err(e) => return Action::Throw(e),
                };
                rest.borrow_mut().props.set(k, Prop::data(v, true, true, true));
            }
            frame.stack.push(Value::Object(rest));
        }

        // -- classes --
        Op::MakeClass(idx) => {
            let super_v = pop!(frame);
            let tmpl = match &frame.code.consts[idx as usize] {
                Const::Class(c) => c.clone(),
                _ => unreachable!(),
            };
            match make_class(ctx, frame, &tmpl, super_v) {
                Ok(v) => frame.stack.push(v),
                Err(e) => return Action::Throw(e),
            }
        }
        Op::CreateThis => {
            let proto_v = match &frame.new_target {
                Value::Object(o) => crate::ops::get_prop(ctx, o, &PropKey::from_str("prototype")),
                _ => Ok(Value::Undefined),
            };
            let proto_v = match proto_v {
                Ok(v) => v,
                Err(e) => return Action::Throw(e),
            };
            let proto = match proto_v {
                Value::Object(p) => Some(p),
                _ => Some(ctx.intrinsics.object_proto.clone()),
            };
            frame.this = Value::Object(Obj::ordinary(proto, ClassTag::Object));
        }
        Op::InitInstanceFields => {
            if let Err(e) = init_instance_fields(ctx, frame) {
                return Action::Throw(e);
            }
        }

        // -- regex / misc --
        Op::RegExp(i1, i2) => {
            let src = match &frame.code.consts[i1 as usize] {
                Const::Val(Value::String(s)) => s.clone(),
                _ => unreachable!(),
            };
            let flags = match &frame.code.consts[i2 as usize] {
                Const::Val(Value::String(s)) => s.clone(),
                _ => unreachable!(),
            };
            match crate::builtins::regexp::create(
                ctx,
                &src.to_string_lossy(),
                &flags.to_string_lossy(),
            ) {
                Ok(v) => frame.stack.push(v),
                Err(e) => return Action::Throw(e),
            }
        }
        Op::TemplateJoin(count) => {
            let parts: Vec<Value> = frame.stack.split_off(frame.stack.len() - count as usize);
            let mut out = String::new();
            for p in parts {
                match crate::ops::to_string(ctx, p) {
                    Ok(s) => out.push_str(&s.to_string_lossy()),
                    Err(e) => return Action::Throw(e),
                }
            }
            frame.stack.push(Value::String(JsString::from_str(&out)));
        }

        // -- control --
        Op::Return => {
            let v = pop!(frame);
            return Action::Return(v);
        }
        Op::ReturnUndef => return Action::Return(Value::Undefined),
        Op::TryStart(t) => {
            frame.try_stack.push(TryEntry {
                catch_pc: t,
                stack_len: frame.stack.len(),
                env_depth: frame.env_depth,
                iter_len: frame.open_iters.len(),
                args_len: frame.args_stack.len(),
            });
        }
        Op::TryEnd => {
            frame.try_stack.pop();
        }
        Op::Throw => {
            let v = pop!(frame);
            return Action::Throw(v);
        }
        Op::ThrowNotDefined(i) => {
            let name = &frame.code.names[i as usize];
            return Action::Throw(ctx.reference_error(&format!("{} is not defined", name)));
        }
        Op::ThrowNotCallable => return Action::Throw(ctx.type_error("not a function")),
        Op::ThrowNotConstructor => return Action::Throw(ctx.type_error("not a constructor")),
        Op::GetLocal(i) => frame.stack.push(frame.locals[i as usize].clone()),
        Op::PutLocal(i) => {
            let v = pop!(frame);
            frame.locals[i as usize] = v;
        }
        Op::IncDecLocal(i, inc, postfix) => {
            let old = frame.locals[i as usize].clone();
            let n = to_num!(ctx, old);
            let new_v = Value::Number(if inc { n + 1.0 } else { n - 1.0 });
            frame.locals[i as usize] = new_v.clone();
            frame
                .stack
                .push(if postfix { Value::Number(n) } else { new_v });
        }
        Op::Dup3 => {
            let v = frame.stack.last().expect("stack").clone();
            frame.stack.push(v);
        }
        Op::PutProp | Op::PutElem => {
            pop!(frame);
            pop!(frame);
        }
    }
    Action::None
}

fn super_call(ctx: &mut Context, frame: &mut Frame, args: Vec<Value>) -> Action {
    let home = match &frame.home_obj {
        Some(h) => h.clone(),
        None => {
            return Action::Throw(ctx.type_error("super called outside of class constructor"))
        }
    };
    let super_ctor = home.borrow().prototype.clone();
    let super_ctor = match super_ctor {
        Some(o) => Value::Object(o),
        None => return Action::Throw(ctx.type_error("super constructor is not callable")),
    };
    let new_target = frame.new_target.clone();
    match construct(ctx, super_ctor, args, new_target) {
        Ok(instance) => {
            frame.this = instance;
            frame.super_called = true;
            if let Err(e) = init_instance_fields(ctx, frame) {
                return Action::Throw(e);
            }
            // `super(...)` evaluates to undefined
            frame.stack.push(Value::Undefined);
            Action::None
        }
        Err(e) => Action::Throw(e),
    }
}

fn start_throw(ctx: &mut Context, frames: &mut Vec<Frame>, v: Value) -> Option<RunResult> {
    let mut v = v;
    loop {
        if frames.is_empty() {
            return Some(RunResult::Thrown(v));
        }
        {
            let frame = frames.last_mut().expect("frame");
            if let Some(entry) = frame.try_stack.pop() {
                frame.stack.truncate(entry.stack_len);
                while frame.env_depth > entry.env_depth {
                    if let Some(p) = frame.env.parent.clone() {
                        frame.env = p;
                    }
                    frame.env_depth -= 1;
                }
                frame.open_iters.truncate(entry.iter_len);
                frame.args_stack.truncate(entry.args_len);
                frame.pc = entry.catch_pc;
                frame.stack.push(v);
                return None;
            }
        }
        let frame = frames.pop().expect("frame");
        for it in frame.open_iters.iter().rev() {
            if let Value::Object(o) = it {
                let _ = crate::ops::iterator_close(ctx, o);
            }
        }
        if let Some(p) = &frame.async_promise {
            crate::builtins::promise::reject_promise(ctx, p, v.clone());
            if let Some(name) = &frame.module_name {
                ctx.mark_module_evaluated(name, false);
            }
            return Some(RunResult::Completed(Value::Undefined));
        }
        // propagate to caller frame
        v = v;
    }
}

/// Inject an exception into a fresh frame stack (used by await rejection).
pub fn throw_into(ctx: &mut Context, frames: &mut Vec<Frame>, v: Value) {
    let _ = start_throw(ctx, frames, v);
}

/// Create the class constructor object and prototype for MakeClass.
fn make_class(
    ctx: &mut Context,
    frame: &mut Frame,
    tmpl: &std::rc::Rc<crate::bytecode::ClassTemplate>,
    super_v: Value,
) -> JsResult<Value> {
    use crate::bytecode::MethKind;
    let has_extends = tmpl.has_extends;
    let super_is_ctor = matches!(&super_v, Value::Object(o) if o.borrow().class == ClassTag::Function);

    let proto = if has_extends {
        if !super_is_ctor {
            if super_v.is_nullish() {
                Obj::ordinary(None, ClassTag::Object)
            } else {
                return Err(ctx.type_error("Class extends value is not a constructor"));
            }
        } else {
            let sp = match &super_v {
                Value::Object(o) => crate::ops::get_prop(ctx, o, &PropKey::from_str("prototype"))?,
                _ => Value::Undefined,
            };
            match sp {
                Value::Object(p) => Obj::ordinary(Some(p), ClassTag::Object),
                _ => return Err(ctx.type_error("Class extends value has invalid prototype")),
            }
        }
    } else {
        Obj::ordinary(Some(ctx.intrinsics.object_proto.clone()), ClassTag::Object)
    };

    let ctor_code: Rc<FuncTemplate> = match &tmpl.ctor {
        Some(c) => c.clone(),
        None => {
            let mut t = FuncTemplate::new(tmpl.name.clone());
            t.is_class_ctor = true;
            if has_extends {
                t.code = vec![
                    Op::InitArgs,
                    Op::GetRestArgs(0),
                    Op::ArgSpread,
                    Op::SuperCallArgs,
                    Op::ReturnUndef,
                ];
            } else {
                t.code = vec![Op::CreateThis, Op::InitInstanceFields, Op::ReturnUndef];
            }
            Rc::new(t)
        }
    };
    *ctor_code.class_info.borrow_mut() = Some(tmpl.clone());

    let ctor_obj = Obj::ordinary(
        Some(if has_extends && super_is_ctor {
            match super_v.as_object() {
                Some(o) => o,
                None => ctx.intrinsics.function_proto.clone(),
            }
        } else {
            ctx.intrinsics.function_proto.clone()
        }),
        ClassTag::Function,
    );
    ctor_obj.borrow_mut().slots = Slots::Function(FunctionData {
        name: JsString::from_str(&tmpl.name),
        length: ctor_code.params.len() as u32,
        kind: FunctionKind::Scripted(ScriptedData {
            code: ctor_code.clone(),
            env: frame.env.clone(),
            arrow_this: None,
            home_obj: Some(ctor_obj.clone()),
        }),
    });
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("name"),
        Prop::data(Value::str(&tmpl.name), false, false, true),
    );
    // every class constructor exposes its prototype object
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("prototype"),
        Prop::data(Value::Object(proto.clone()), true, false, false),
    );
    proto.borrow_mut().props.set(
        PropKey::from_str("constructor"),
        Prop::data(Value::Object(ctor_obj.clone()), true, false, true),
    );

    install_methods(ctx, &proto, &proto, &tmpl.proto_methods, frame)?;
    install_methods(ctx, &ctor_obj, &ctor_obj, &tmpl.static_methods, frame)?;

    // static fields: evaluate now with this = class
    for f in &tmpl.static_fields {
        let key_v = eval_field_key(ctx, frame, &f.key)?;
        let init_fn = make_fn_obj(
            ctx,
            f.init.clone(),
            frame.env.clone(),
            None,
            Some(ctor_obj.clone()),
        );
        let v = ctx.call_value(init_fn, Value::Object(ctor_obj.clone()), vec![])?;
        let key = crate::ops::to_property_key(ctx, key_v)?;
        ctor_obj
            .borrow_mut()
            .props
            .set(key, Prop::data(v, true, true, true));
    }

    // runtime instance fields: (key, init fn) pairs stashed on the ctor
    let mut stash_items = Vec::new();
    for f in &tmpl.fields {
        let key_v = eval_field_key(ctx, frame, &f.key)?;
        let init_fn = make_fn_obj(
            ctx,
            f.init.clone(),
            frame.env.clone(),
            None,
            Some(ctor_obj.clone()),
        );
        stash_items.push(key_v);
        stash_items.push(init_fn);
    }
    let stash = ctx.new_array(stash_items);
    ctor_obj.borrow_mut().props.set(
        PropKey::from_str("%%fields"),
        Prop::data(Value::Object(stash), false, false, false),
    );

    Ok(Value::Object(ctor_obj))
}

fn eval_field_key(
    ctx: &mut Context,
    frame: &mut Frame,
    key: &crate::bytecode::MethKey,
) -> JsResult<Value> {
    match key {
        crate::bytecode::MethKey::Str(s) => Ok(Value::str(s)),
        crate::bytecode::MethKey::KeyFunc(t) => {
            let f = make_fn_obj(ctx, t.clone(), frame.env.clone(), None, None);
            ctx.call_value(f, Value::Undefined, vec![])
        }
        crate::bytecode::MethKey::Computed => Ok(Value::Undefined),
    }
}

fn init_instance_fields(ctx: &mut Context, frame: &mut Frame) -> JsResult<()> {
    if frame.fields_inited {
        return Ok(());
    }
    frame.fields_inited = true;
    let ctor_obj = match &frame.closure_obj {
        Some(c) => c.clone(),
        None => return Ok(()),
    };
    let stash = crate::ops::get_prop(ctx, &ctor_obj, &PropKey::from_str("%%fields"))?;
    let stash_arr = match stash {
        Value::Object(o) => o,
        _ => return Ok(()),
    };
    let items = crate::builtins::array::dense_elements(ctx, &stash_arr);
    let this = frame.this.clone();
    if let Value::Object(this_obj) = &this {
        let mut i = 0;
        while i + 1 < items.len() {
            let key_v = items[i].clone();
            let init_fn = items[i + 1].clone();
            i += 2;
            let v = ctx.call_value(init_fn, this.clone(), vec![])?;
            let key = crate::ops::to_property_key(ctx, key_v)?;
            this_obj
                .borrow_mut()
                .props
                .set(key, Prop::data(v, true, true, true));
        }
    }
    Ok(())
}

fn install_methods(
    ctx: &mut Context,
    target: &Obj,
    home: &Obj,
    methods: &[crate::bytecode::ClassMeth],
    frame: &mut Frame,
) -> JsResult<()> {
    use crate::bytecode::MethKind;
    for m in methods {
        let key_v = eval_field_key(ctx, frame, &m.key)?;
        let key = crate::ops::to_property_key(ctx, key_v)?;
        let fn_obj = make_fn_obj(
            ctx,
            m.func.clone(),
            frame.env.clone(),
            None,
            Some(home.clone()),
        );
        match m.kind {
            MethKind::Method => {
                target.borrow_mut().props.set(key, Prop::data(fn_obj, true, true, true));
            }
            MethKind::Getter => {
                target.borrow_mut().props.set(
                    key,
                    Prop {
                        value: Value::Undefined,
                        get: Some(fn_obj),
                        set: None,
                        writable: false,
                        enumerable: true,
                        configurable: true,
                    },
                );
            }
            MethKind::Setter => {
                let existing = target.borrow().props.get(&key).cloned();
                match existing {
                    Some(p) if p.get.is_some() => {
                        target.borrow_mut().props.set(
                            key,
                            Prop {
                                value: Value::Undefined,
                                get: p.get,
                                set: Some(fn_obj),
                                writable: false,
                                enumerable: true,
                                configurable: true,
                            },
                        );
                    }
                    _ => {
                        target.borrow_mut().props.set(
                            key,
                            Prop {
                                value: Value::Undefined,
                                get: None,
                                set: Some(fn_obj),
                                writable: false,
                                enumerable: true,
                                configurable: true,
                            },
                        );
                    }
                }
            }
        }
    }
    Ok(())
}
