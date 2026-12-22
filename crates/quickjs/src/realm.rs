//! Realm / execution context: global object, intrinsics, module registry,
//! job queue (mirrors quickjs's JSContext / JSRuntime).

use crate::ast::{ExportClause, ImportClause};
use crate::builtins::promise::{reject_promise, resolve_promise};
use crate::bytecode::FuncTemplate;
use crate::error::{JsError, JsResult};
use crate::interp::{self, Env};
use crate::value::*;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

/// A pending microtask / continuation.
pub type Job = Box<dyn FnOnce(&mut Context)>;

/// A background I/O task: poll on the main thread; when it yields Some,
/// the promise settles. The closure owns its channel receiver — the actual
/// network work runs on an OS worker thread (multi-core HTTP).
pub struct PendingTask {
    pub promise: Obj,
    pub poll: Box<dyn FnMut(&mut Context) -> Option<JsResult<Value>>>,
}

/// Module loader provided by the embedder: name → source code.
pub type ModuleLoader = Rc<dyn Fn(&mut Context, &str) -> Result<String, String>>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ModuleState {
    Instantiating,
    Linked,
    Evaluating,
    Evaluated,
    Errored,
}

pub struct ModuleRecord {
    pub env: Rc<Env>,
    pub namespace: Obj,
    pub state: ModuleState,
    /// exported name → local binding name (or re-export chain)
    pub exports: HashMap<String, String>,
    /// re-exports: exported name → (module, remote name)
    pub reexports: HashMap<String, (String, String)>,
    pub star_from: Vec<String>,
    pub func: Option<Rc<FuncTemplate>>,
    pub promise: Option<Obj>,
}

/// Well-known symbols.
pub struct WellKnown {
    pub async_iterator: Sym,
    pub has_instance: Sym,
    pub iterator: Sym,
    pub match_: Sym,
    pub replace: Sym,
    pub search: Sym,
    pub split: Sym,
    pub species: Sym,
    pub to_primitive: Sym,
    pub to_string_tag: Sym,
    pub is_concat_spreadable: Sym,
}

/// Intrinsic objects (prototypes & constructors).
pub struct Intrinsics {
    pub object_proto: Obj,
    pub function_proto: Obj,
    pub array_proto: Obj,
    pub string_proto: Obj,
    pub number_proto: Obj,
    pub boolean_proto: Obj,
    pub symbol_proto: Obj,
    pub error_proto: Obj,
    pub error_ctor: Obj,
    pub error_ctors: HashMap<&'static str, Obj>,
    pub map_proto: Obj,
    pub set_proto: Obj,
    pub weakmap_proto: Obj,
    pub weakset_proto: Obj,
    pub regexp_proto: Obj,
    pub date_proto: Obj,
    pub promise_proto: Obj,
    pub generator_proto: Obj,
    pub iter_proto: Obj,
    pub string_iter_proto: Obj,
    pub array_iter_proto: Obj,
    pub map_iter_proto: Obj,
    pub set_iter_proto: Obj,
    pub math_obj: Obj,
    pub json_obj: Obj,
    pub reflect_obj: Obj,
    pub console_obj: Obj,
    pub object_ctor: Obj,
    pub function_ctor: Obj,
    pub array_ctor: Obj,
    pub string_ctor: Obj,
    pub number_ctor: Obj,
    pub boolean_ctor: Obj,
    pub symbol_ctor: Obj,
    pub map_ctor: Obj,
    pub set_ctor: Obj,
    pub weakmap_ctor: Obj,
    pub weakset_ctor: Obj,
    pub regexp_ctor: Obj,
    pub date_ctor: Obj,
    pub promise_ctor: Obj,
}

pub struct Context {
    pub global: Obj,
    pub intrinsics: Intrinsics,
    pub well_known: WellKnown,
    pub jobs: VecDeque<Job>,
    /// (due_ms, seq, func, args)
    pub timers: Vec<(f64, u64, Value, Vec<Value>)>,
    pub timer_seq: u64,
    pub modules: HashMap<String, ModuleRecord>,
    pub module_loader: Option<ModuleLoader>,
    pub strict: bool,
    pub symbol_counter: u64,
    pub symbol_registry: HashMap<String, Sym>,
    /// clock for Date.now / timers; overridable by embedders
    pub clock: Box<dyn Fn() -> f64>,
    /// native→JS recursion depth (guards against call-bomb callbacks)
    pub call_depth: usize,
    /// background I/O tasks awaiting completion (parallel HTTP etc.)
    pub pending_tasks: Vec<PendingTask>,
}

impl Context {
    pub fn new() -> Context {
        crate::builtins::init_context()
    }

    // -- errors -----------------------------------------------------------

    pub fn throw_error_of(&mut self, kind: &str, msg: &str) -> Value {
        crate::ops::create_error(self, kind, msg)
    }

    pub fn type_error(&mut self, msg: impl AsRef<str>) -> Value {
        self.throw_error_of("TypeError", msg.as_ref())
    }

    pub fn range_error(&mut self, msg: impl AsRef<str>) -> Value {
        self.throw_error_of("RangeError", msg.as_ref())
    }

    pub fn reference_error(&mut self, msg: impl AsRef<str>) -> Value {
        self.throw_error_of("ReferenceError", msg.as_ref())
    }

    pub fn syntax_error(&mut self, msg: impl AsRef<str>) -> Value {
        self.throw_error_of("SyntaxError", msg.as_ref())
    }

    pub fn get_error_ctor(&self, kind: &str) -> Option<Obj> {
        self.intrinsics.error_ctors.get(kind).cloned()
    }

    pub fn in_strict(&self) -> bool {
        self.strict
    }

    // -- object constructors ------------------------------------------------

    pub fn new_object(&self) -> Obj {
        Obj::ordinary(Some(self.intrinsics.object_proto.clone()), ClassTag::Object)
    }

    pub fn new_array(&self, items: Vec<Value>) -> Obj {
        let arr = Obj::ordinary(Some(self.intrinsics.array_proto.clone()), ClassTag::Array);
        arr.borrow_mut().slots = Slots::ArrayElements(RefCell::new(
            items.iter().map(|v| Some(v.clone())).collect(),
        ));
        arr.borrow_mut().props.set(
            PropKey::from_str("length"),
            Prop::data(Value::int(items.len() as i64), true, false, false),
        );
        arr
    }

    pub fn new_native_fn(&self, name: &str, length: u32, f: crate::value::NativeFn) -> Value {
        let obj = Obj::ordinary(Some(self.intrinsics.function_proto.clone()), ClassTag::Function);
        obj.borrow_mut().slots = Slots::Function(FunctionData {
            name: JsString::from_str(name),
            length,
            kind: FunctionKind::Native(f),
        });
        obj.borrow_mut().props.set(
            PropKey::from_str("name"),
            Prop::data(Value::str(name), false, false, true),
        );
        obj.borrow_mut().props.set(
            PropKey::from_str("length"),
            Prop::data(Value::int(length as i64), false, false, true),
        );
        Value::Object(obj)
    }

    pub fn new_symbol(&mut self, desc: Option<JsString>) -> Sym {
        self.symbol_counter += 1;
        Sym(Rc::new(SymbolData {
            id: self.symbol_counter,
            description: desc,
        }))
    }

    pub fn symbol_for(&mut self, key: &str) -> Sym {
        if let Some(s) = self.symbol_registry.get(key) {
            return s.clone();
        }
        let s = self.new_symbol(Some(JsString::from_str(key)));
        self.symbol_registry.insert(key.to_string(), s.clone());
        s
    }

    // -- function calls -----------------------------------------------------

    /// Call any function value. Generators return generator objects; async
    /// functions return promises (driven via the job queue).
    pub fn call_value(&mut self, f: Value, this: Value, args: Vec<Value>) -> JsResult<Value> {
        if self.call_depth > 256 {
            return Err(self.range_error("Maximum call stack size exceeded"));
        }
        self.call_depth += 1;
        let r = self.call_value_inner(f, this, args);
        self.call_depth -= 1;
        r
    }

    fn call_value_inner(&mut self, f: Value, this: Value, args: Vec<Value>) -> JsResult<Value> {
        let obj = match &f {
            Value::Object(o) if o.borrow().class == ClassTag::Function => o.clone(),
            _ => return Err(self.type_error("not a function")),
        };
        let kind = match &obj.borrow().slots {
            Slots::Function(fd) => match &fd.kind {
                FunctionKind::Native(_) => None,
                FunctionKind::Scripted(sd) => Some((
                    sd.code.clone(),
                    sd.env.clone(),
                    sd.arrow_this.clone(),
                    sd.home_obj.clone(),
                )),
                FunctionKind::Bound { .. } => None,
            },
            _ => None,
        };
        // bound functions resolved generically below
        let is_bound = matches!(
            &obj.borrow().slots,
            Slots::Function(FunctionData { kind: FunctionKind::Bound { .. }, .. })
        );
        if is_bound {
            let (target, bthis, bargs) = match &obj.borrow().slots {
                Slots::Function(FunctionData { kind: FunctionKind::Bound { target, this, args }, .. }) => {
                    (target.clone(), this.clone(), args.clone())
                }
                _ => unreachable!(),
            };
            let mut all = bargs;
            all.extend(args);
            return self.call_value(target, bthis, all);
        }
        match kind {
            None => {
                // native
                let nf = match &obj.borrow().slots {
                    Slots::Function(fd) => match &fd.kind {
                        FunctionKind::Native(nf) => nf.clone(),
                        _ => unreachable!(),
                    },
                    _ => unreachable!(),
                };
                nf(self, this, args)
            }
            Some((code, env, arrow_this, home)) => {
                if code.is_generator {
                    // calling a generator function returns a generator object
                    let gen = Obj::ordinary(
                        Some(self.intrinsics.generator_proto.clone()),
                        ClassTag::Generator,
                    );
                    let call_env = Rc::new(Env::new(Some(env)));
                    let frame = interp::make_frame(
                        code,
                        call_env,
                        arrow_this,
                        home,
                        this,
                        args,
                        Some(Value::Object(obj.clone())),
                    );
                    gen.borrow_mut().slots = Slots::Generator(RefCell::new(GeneratorData {
                        state: GeneratorState::SuspendedStart,
                        initial_frame: None,
                    }));
                    crate::builtins::generator::set_initial_frame(&gen, frame);
                    Ok(Value::Object(gen))
                } else if code.is_async {
                    // async function: returns a promise
                    let promise = crate::builtins::promise::new_promise(self);
                    let call_env = Rc::new(Env::new(Some(env)));
                    let mut frame = interp::make_frame(
                        code,
                        call_env,
                        arrow_this,
                        home,
                        this,
                        args,
                        Some(Value::Object(obj.clone())),
                    );
                    frame.async_promise = Some(promise.clone());
                    crate::builtins::promise::drive_async(self, frame, promise)
                } else {
                    let call_env = Rc::new(Env::new(Some(env)));
                    let mut frames = Vec::new();
                    frames.push(interp::make_frame(
                        code,
                        call_env,
                        arrow_this,
                        home,
                        this,
                        args,
                        Some(Value::Object(obj.clone())),
                    ));
                    match interp::run(self, &mut frames) {
                        interp::RunResult::Completed(v) => Ok(v),
                        interp::RunResult::Thrown(e) => Err(e),
                        _ => Err(self.type_error("unexpected suspension")),
                    }
                }
            }
        }
    }

    /// Construct: `new f(...args)` with explicit new.target.
    pub fn construct(&mut self, f: Value, args: Vec<Value>, new_target: Value) -> JsResult<Value> {
        interp::construct(self, f, args, new_target)
    }

    // -- jobs & timers --------------------------------------------------------

    pub fn enqueue_job(&mut self, job: Job) {
        self.jobs.push_back(job);
    }

    pub fn now_ms(&self) -> f64 {
        (self.clock)()
    }

    pub fn set_timeout(&mut self, func: Value, args: Vec<Value>, delay_ms: f64) -> u64 {
        self.timer_seq += 1;
        let id = self.timer_seq;
        let due = self.now_ms() + delay_ms.max(0.0);
        self.timers.push((due, id, func, args));
        self.timers.sort_by_key(|(d, s, _, _)| ((*d * 1000.0) as i64, *s));
        id
    }

    pub fn clear_timeout(&mut self, id: u64) {
        self.timers.retain(|(_, i, _, _)| *i != id);
    }

    pub fn next_timer_delay_ms(&self) -> Option<f64> {
        self.timers.first().map(|(d, _, _, _)| {
            let now = self.now_ms();
            (d - now).max(0.0)
        })
    }

    /// Run all due timers (one pass). Returns count of timers run.
    pub fn run_due_timers(&mut self) -> usize {
        let now = self.now_ms();
        let mut to_run: Vec<(f64, u64, Value, Vec<Value>)> = Vec::new();
        let mut remaining: Vec<(f64, u64, Value, Vec<Value>)> = Vec::new();
        for t in self.timers.drain(..) {
            if t.0 <= now {
                to_run.push(t);
            } else {
                remaining.push(t);
            }
        }
        self.timers = remaining;
        let n = to_run.len();
        for (_, _, f, args) in to_run {
            if f.is_callable() {
                let _ = self.call_value(f, Value::Undefined, args);
            }
        }
        n
    }

    /// Drain the promise job queue. Returns the first uncaught error.
    /// Register a background task bound to a promise.
    pub fn add_pending_task(&mut self, task: PendingTask) {
        self.pending_tasks.push(task);
    }

    /// Poll background tasks; settle promises whose I/O completed.
    pub fn poll_pending_tasks(&mut self) {
        let trace = std::env::var("QJS_TRACE").is_ok();
        if trace && !self.pending_tasks.is_empty() {
            eprintln!("[poll] tasks={}", self.pending_tasks.len());
        }
        let dummy_maker = || -> Box<dyn FnMut(&mut Context) -> Option<JsResult<Value>>> {
            Box::new(|_ctx| None)
        };
        let mut finished: Vec<(Obj, Box<dyn FnMut(&mut Context) -> Option<JsResult<Value>>>, JsResult<Value>)> =
            Vec::new();
        let mut i = 0;
        while i < self.pending_tasks.len() {
            let p = self.pending_tasks[i].promise.clone();
            let mut poll =
                std::mem::replace(&mut self.pending_tasks[i].poll, dummy_maker());
            match poll(self) {
                Some(r) => {
                    // slot is done: drop it and finish the promise
                    self.pending_tasks.swap_remove(i);
                    finished.push((p, poll, r));
                    continue;
                }
                None => {
                    // still in flight: restore poll and move on
                    self.pending_tasks[i].poll = poll;
                    let _ = p;
                    i += 1;
                }
            }
        }
        for (p, mut poll, r) in finished {
            match r {
                Ok(v) => resolve_promise(self, &p, v),
                Err(e) => reject_promise(self, &p, e),
            }
        }
    }

    pub fn run_jobs(&mut self) -> JsResult<()> {
        while let Some(job) = self.jobs.pop_front() {
            job(self);
        }
        Ok(())
    }

    /// Run jobs and due timers until both are empty (CLI event loop).
    pub fn run_event_loop(&mut self) -> JsResult<()> {
        loop {
            self.run_jobs()?;
            self.poll_pending_tasks();
            self.run_jobs()?;
            // settle-point: nothing left to do now or later
            if self.timers.is_empty()
                && self.pending_tasks.is_empty()
                && self.jobs.is_empty()
            {
                break;
            }
            // sleep until due (best-effort busy wait for CLI)
            let delay = self.next_timer_delay_ms().unwrap_or(0.0);
            if delay > 0.0 {
                std::thread::sleep(std::time::Duration::from_millis(delay.min(50.0) as u64));
            } else {
                self.run_due_timers();
            }
        }
        Ok(())
    }

    // -- modules -----------------------------------------------------------

    pub fn set_module_loader(&mut self, loader: ModuleLoader) {
        self.module_loader = Some(loader);
    }

    /// Inspect a promise's settled state (None while pending).
    pub fn promise_state(&self, p: &Obj) -> Option<Result<Value, Value>> {
        match &p.borrow().slots {
            Slots::Promise(d) => match &d.borrow().state {
                PromiseState::Pending { .. } => None,
                PromiseState::Fulfilled(v) => Some(Ok(v.clone())),
                PromiseState::Rejected(e) => Some(Err(e.clone())),
            },
            _ => None,
        }
    }

    pub fn mark_module_evaluated(&mut self, name: &str, ok: bool) {
        if let Some(rec) = self.modules.get_mut(name) {
            rec.state = if ok {
                ModuleState::Evaluated
            } else {
                ModuleState::Errored
            };
        }
    }

    /// Evaluate a module from source under a fixed name; returns namespace.
    /// Used by embedders to drive remote module loading (mirror of the app's
    /// BytecodeModuleLoader + jsRunQuick bytecode path).
    pub fn load_named_module(&mut self, name: &str, source: &str) -> JsResult<Obj> {
        if let Some(rec) = self.modules.get(name) {
            if rec.state == ModuleState::Evaluated {
                return Ok(rec.namespace.clone());
            }
        }
        self.eval_module_source(name, source)?;
        let rec = self.modules.get(name).expect("module registered");
        Ok(rec.namespace.clone())
    }

    pub fn load_module(&mut self, name: &str) -> JsResult<Obj> {
        // normalize name
        let name = name.to_string();
        if let Some(rec) = self.modules.get(&name) {
            if rec.state == ModuleState::Evaluated {
                return Ok(rec.namespace.clone());
            }
        }
        let _ = 0;
        let loader = self
            .module_loader
            .clone()
            .ok_or_else(|| self.type_error("no module loader registered"))?;
        let source = loader(self, &name).map_err(|e| self.type_error(&format!("module '{}' load error: {}", name, e)))?;
        let promise = self.eval_module_source(&name, &source)?;
        // for the CLI/event-loop flow the namespace is what matters
        let rec = self.modules.get(&name).expect("module registered");
        let _ = promise;
        Ok(rec.namespace.clone())
    }

    pub fn eval_module_source(&mut self, name: &str, source: &str) -> JsResult<Obj> {
        if let Some(rec) = self.modules.get(name) {
            // already registered (circular import): return its promise/namespace
            if let Some(p) = &rec.promise {
                return Ok(p.clone());
            }
            return Ok(rec.namespace.clone());
        }
        let mut prog = crate::parser::parse_program(source, true)
            .map_err(|e| self.syntax_error(&e.message))?;
        // `export <decl>` / `export default <decl>`: append to the module body
        for e in &prog.exports {
            match &e.clause {
                ExportClause::Default(stmt, _) => {
                    prog.body.push((**stmt).clone());
                }
                ExportClause::Decl(stmts) => {
                    for s in stmts {
                        prog.body.push(s.clone());
                    }
                }
                _ => {}
            }
        }
        let func = crate::compiler::compile_program(&prog)
            .map_err(|e| self.syntax_error(&e.message))?;
        // create module env & record BEFORE loading deps (cycles)
        let env = Rc::new(Env::new(None));
        let namespace = Obj::ordinary(
            Some(self.intrinsics.object_proto.clone()),
            ClassTag::Object,
        );
        namespace.borrow_mut().props.set(
            PropKey::Sym(self.well_known.to_string_tag.clone()),
            Prop::data(Value::str("Module"), false, false, false),
        );
        self.modules.insert(
            name.to_string(),
            ModuleRecord {
                env: env.clone(),
                namespace: namespace.clone(),
                state: ModuleState::Instantiating,
                exports: HashMap::new(),
                reexports: HashMap::new(),
                star_from: Vec::new(),
                func: Some(func.clone()),
                promise: None,
            },
        );

        // load dependencies
        let dep_names: Vec<String> = prog.imports.iter().map(|i| i.module.clone()).collect();
        for dep in &dep_names {
            let resolved = self.resolve_module_name(&name, dep);
            self.load_module(&resolved)?;
        }

        // build export map
        let rec = self.modules.get_mut(name).expect("module");
        rec.state = ModuleState::Linked;
        let mut exports: HashMap<String, String> = HashMap::new();
        let mut reexports: HashMap<String, (String, String)> = HashMap::new();
        for e in &prog.exports {
            match &e.clause {
                ExportClause::Decl(stmts) => {
                    for s in stmts {
                        match s {
                            crate::ast::Stmt::Function(f) => {
                                exports.insert(f.name.clone(), f.name.clone());
                            }
                            crate::ast::Stmt::Class(c) => {
                                if let Some(n) = &c.name {
                                    exports.insert(n.clone(), n.clone());
                                }
                            }
                            crate::ast::Stmt::Var(_, ds) => {
                                for d in ds {
                                    if let crate::ast::Pattern::Ident(n) = &d.pattern {
                                        exports.insert(n.clone(), n.clone());
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                ExportClause::Named(pairs) => {
                    if e.module.is_some() {
                        for (local, exported) in pairs {
                            let ex = exported.clone().unwrap_or_else(|| local.clone());
                            reexports.insert(ex, (e.module.clone().unwrap(), local.clone()));
                        }
                    } else {
                        for (local, exported) in pairs {
                            let ex = exported.clone().unwrap_or_else(|| local.clone());
                            exports.insert(ex, local.clone());
                        }
                    }
                }
                ExportClause::StarFrom(ns, _) => {
                    let _ = ns; // export * as ns from "m" — treat as reexport
                }
                ExportClause::Default(_, local) => {
                    exports.insert("default".to_string(), local.clone());
                }
            }
        }

        let mut star_names = Vec::new();
        for e in &prog.exports {
            if let ExportClause::StarFrom(_, _) = &e.clause {
                if let Some(m) = &e.module {
                    let resolved = self.resolve_module_name(name, m);
                    star_names.push(resolved);
                }
            }
        }
        {
            let rec = self.modules.get_mut(name).expect("module");
            rec.exports = exports;
            rec.reexports = reexports;
            rec.star_from = star_names;
        }

        // bind imports into module env
        let rec_exports_snapshot: Vec<(String, Option<crate::ast::ImportClause>)> = prog
            .imports
            .iter()
            .map(|i| (i.module.clone(), i.clause.clone()))
            .collect();
        for (dep, clause) in rec_exports_snapshot {
            let resolved = self.resolve_module_name(name, &dep);
            match clause {
                None => {} // side-effect only
                Some(ImportClause::Default(local)) => {
                    self.bind_import(&env, &resolved, "default", &local)?;
                }
                Some(ImportClause::Namespace(local)) => {
                    let ns = self.load_module(&resolved)?;
                    env.vars.borrow_mut().insert(
                        local.clone(),
                        interp::Binding {
                            value: Value::Object(ns),
                            kind: interp::BindingKind::Const,
                            initialized: true,
                        indirect: false,
                        },
                    );
                }
                Some(ImportClause::Named(pairs)) => {
                    for (imported, local) in pairs {
                        let local = local.unwrap_or_else(|| imported.clone());
                        self.bind_import(&env, &resolved, &imported, &local)?;
                    }
                }
            }
        }

        // hoist module-scope function declarations & vars
        {
            let mut vars = Vec::new();
            let mut funcs: Vec<&crate::ast::FuncDecl> = Vec::new();
            crate::compiler::collect_var_decls_public(&prog.body, &mut vars, &mut funcs);
            for f in &funcs {
                let t = crate::compiler::compile_func(f, false, false, false);
                let closure = self.make_closure_obj(t, env.clone(), None, None);
                env.vars.borrow_mut().insert(
                    f.name.clone(),
                    interp::Binding {
                        value: closure,
                        kind: interp::BindingKind::Var,
                        initialized: true,
                    indirect: false,
                    },
                );
            }
            for v in &vars {
                if !env.vars.borrow().contains_key(v) {
                    env.vars.borrow_mut().insert(
                        v.clone(),
                        interp::Binding {
                            value: Value::Undefined,
                            kind: interp::BindingKind::Var,
                            initialized: true,
                        indirect: false,
                        },
                    );
                }
            }
            // let/const TDZ declarations
            let mut lets = Vec::new();
            crate::compiler::collect_let_decls_public(&prog.body, &mut lets);
            for l in &lets {
                if !env.vars.borrow().contains_key(l) {
                    env.vars.borrow_mut().insert(
                        l.clone(),
                        interp::Binding {
                            value: Value::Undefined,
                            kind: interp::BindingKind::Let,
                            initialized: false,
                        indirect: false,
                        },
                    );
                }
            }
        }

        // namespace object: accessor per export (live bindings)
        {
            let export_names: Vec<String> = {
                let rec = self.modules.get(name).unwrap();
                let mut names: Vec<String> = rec.exports.keys().cloned().collect();
                names.extend(rec.reexports.keys().cloned());
                names
            };
            for ex in export_names {
                let getter_env = self.modules.get(name).unwrap().env.clone();
                let ex_clone = ex.clone();
                let module_name = name.to_string();
                let getter = self.new_native_fn(&format!("get {}", ex), 0, Rc::new(
                    move |ctx: &mut Context, _this: Value, _args: Vec<Value>| {
                        ctx.get_module_export(&module_name, &ex_clone)
                    },
                ));
                namespace.borrow_mut().props.set(
                    PropKey::Str(JsString::from_str(&ex)),
                    Prop {
                        value: Value::Undefined,
                        get: Some(getter),
                        set: None,
                        writable: false,
                        enumerable: true,
                        configurable: false,
                    },
                );
            }
            // star exports: copy names (non-conflicting) as accessors too
            let stars = self.modules.get(name).unwrap().star_from.clone();
            for sm in stars {
                let _ = self.load_module(&sm); // ensure loaded
                let star_exports = self.module_export_names(&sm);
                for ex in star_exports {
                    if namespace.borrow().props.contains(&PropKey::Str(JsString::from_str(&ex))) {
                        continue;
                    }
                    let getter_env_src = sm.clone();
                    let ex_clone = ex.clone();
                    let getter = self.new_native_fn(&format!("get {}", ex), 0, Rc::new(
                        move |ctx: &mut Context, _this: Value, _args: Vec<Value>| {
                            ctx.get_module_export(&getter_env_src, &ex_clone)
                        },
                    ));
                    namespace.borrow_mut().props.set(
                        PropKey::Str(JsString::from_str(&ex)),
                        Prop {
                            value: Value::Undefined,
                            get: Some(getter),
                            set: None,
                            writable: false,
                            enumerable: true,
                            configurable: false,
                        },
                    );
                }
            }
        }

        // evaluate module body
        let rec_func = self.modules.get(name).unwrap().func.clone().expect("module func");
        let promise = crate::builtins::promise::new_promise(self);
        {
            let rec = self.modules.get_mut(name).unwrap();
            rec.state = ModuleState::Evaluating;
            rec.promise = Some(promise.clone());
        }
        let mut frame = interp::make_frame(
            rec_func,
            env.clone(),
            None,
            None,
            Value::Undefined,
            Vec::new(),
            None,
        );
        frame.async_promise = Some(promise.clone());
        frame.is_module_body = true;
        frame.module_name = Some(name.to_string());
        crate::builtins::promise::drive_async(self, frame, promise.clone())?;
        Ok(promise)
    }

    fn make_closure_obj(
        &self,
        code: Rc<FuncTemplate>,
        env: Rc<Env>,
        arrow_this: Option<Value>,
        home: Option<Obj>,
    ) -> Value {
        let obj = Obj::ordinary(Some(self.intrinsics.function_proto.clone()), ClassTag::Function);
        obj.borrow_mut().slots = Slots::Function(FunctionData {
            name: JsString::from_str(&code.name),
            length: code.params.len() as u32,
            kind: FunctionKind::Scripted(crate::value::ScriptedData {
                code,
                env,
                arrow_this,
                home_obj: home,
            }),
        });
        Value::Object(obj)
    }

    pub fn resolve_module_name(&self, parent: &str, dep: &str) -> String {
        if dep.starts_with('/') && !dep.starts_with("//") {
            return match parent.find("://") {
                Some(scheme_end) => {
                    let scheme_end = scheme_end + 3;
                    let authority_end = parent[scheme_end..]
                        .find('/')
                        .map(|index| scheme_end + index)
                        .unwrap_or(parent.len());
                    format!("{}{dep}", &parent[..authority_end])
                }
                None => dep.to_string(),
            };
        }
        if dep.starts_with("./") || dep.starts_with("../") {
            let base = match parent.rfind('/') {
                Some(i) => &parent[..i],
                None => "",
            };
            let (root, base_path) = match base.find("://") {
                Some(index) => (&base[..index + 3], &base[index + 3..]),
                None => ("", base),
            };
            let mut parts: Vec<&str> = base_path
                .split('/')
                .filter(|part| !part.is_empty() && *part != ".")
                .collect();
            for segment in dep.split('/') {
                match segment {
                    "" | "." => {}
                    ".." => {
                        if parts.len() > if root.is_empty() { 0 } else { 1 } {
                            parts.pop();
                        }
                    }
                    other => parts.push(other),
                }
            }
            format!("{root}{}", parts.join("/"))
        } else {
            dep.to_string()
        }
    }

    fn bind_import(
        &mut self,
        env: &Rc<Env>,
        dep: &str,
        imported: &str,
        local: &str,
    ) -> JsResult<()> {
        let dep_env = self.modules.get(dep).map(|r| r.env.clone());
        let dep_env = match dep_env {
            Some(e) => e,
            None => {
                let _ = self.load_module(dep)?;
                self.modules.get(dep).expect("dep").env.clone()
            }
        };
        // resolve the imported name through the target module's exports map,
        // falling back to re-exports and star exports
        let local_name = {
            let rec = self.modules.get(dep).expect("dep");
            if let Some(local) = rec.exports.get(imported) {
                local.clone()
            } else if let Some((dep2, remote)) = rec.reexports.get(imported).cloned() {
                // two-hop: follow the re-export chain
                let rec2 = self.modules.get(&dep2).expect("reexport dep");
                rec2.exports.get(&remote).cloned().unwrap_or(remote)
            } else {
                // star exports: search each star module
                let mut found = imported.to_string();
                for sm in rec.star_from.clone() {
                    if let Some(rec2) = self.modules.get(&sm) {
                        if rec2.exports.contains_key(imported) {
                            found = format!("*{}:{}", sm, imported);
                            break;
                        }
                    }
                }
                found
            }
        };
        // star-exported names get an indirect ref resolved at access time
        let binding_value = if let Some(stripped) = local_name.strip_prefix('*') {
            let (sm, remote) = stripped.split_once(':').unwrap();
            Value::Object(crate::interp::make_indirect_export_ref(sm.to_string(), remote.to_string()))
        } else {
            Value::Object(interp::make_binding_ref(dep_env, local_name))
        };
        let binding = interp::Binding {
            value: binding_value,
            kind: interp::BindingKind::Const,
            initialized: true,
            indirect: true,
        };
        env.vars.borrow_mut().insert(local.to_string(), binding);
        Ok(())
    }

    pub fn get_module_export(&mut self, module: &str, name: &str) -> JsResult<Value> {
        if !self.modules.contains_key(module) {
            return Err(self.type_error(&format!("unknown module {}", module)));
        }
        // direct export
        let (env, local) = {
            let rec = self.modules.get(module).expect("module");
            match rec.exports.get(name) {
                Some(local) => (rec.env.clone(), local.clone()),
                None => (rec.env.clone(), String::new()),
            }
        };
        if !local.is_empty() {
            return interp::env_get(self, &env, &local);
        }
        let reexport = {
            let rec = self.modules.get(module).expect("module");
            rec.reexports.get(name).cloned()
        };
        if let Some((dep, remote)) = reexport {
            return self.get_module_export(&dep, &remote);
        }
        // star exports
        let stars = {
            let rec = self.modules.get(module).expect("module");
            rec.star_from.clone()
        };
        for sm in stars {
            if self.module_export_names(&sm).contains(&name.to_string()) {
                return self.get_module_export(&sm, name);
            }
        }
        Err(self.syntax_error(&format!("module '{}' has no export named '{}'", module, name)))
    }

    pub fn module_export_names(&mut self, module: &str) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        if let Some(rec) = self.modules.get(module) {
            names.extend(rec.exports.keys().cloned());
            let stars = rec.star_from.clone();
            for sm in stars {
                for n in self.module_export_names(&sm) {
                    if !names.contains(&n) {
                        names.push(n);
                    }
                }
            }
        }
        names
    }

    // -- eval ---------------------------------------------------------------

    pub fn eval(&mut self, source: &str) -> JsResult<Value> {
        self.eval_with_options(source, false)
    }

    pub fn eval_with_options(&mut self, source: &str, is_module: bool) -> JsResult<Value> {
        if is_module {
            let prev_strict = self.strict;
            self.strict = true;
            let r = self
                .eval_module_source("::main", source)
                .map(|p| Value::Object(p));
            self.strict = prev_strict;
            return r;
        }
        let prog = crate::parser::parse_program(source, false)
            .map_err(|e| self.syntax_error(&e.message))?;
        let prev_strict = self.strict;
        self.strict = false;
        let func = crate::compiler::compile_program(&prog)
            .map_err(|e| self.syntax_error(&e.message))?;
        let env = Rc::new(Env::new(None));
        let mut frame = interp::make_frame(
            func,
            env,
            None,
            None,
            Value::Undefined,
            Vec::new(),
            None,
        );
        let mut frames = Vec::new();
        frames.push(frame);
        let r = interp::run(self, &mut frames);
        self.strict = prev_strict;
        match r {
            interp::RunResult::Completed(v) => Ok(v),
            interp::RunResult::Thrown(e) => Err(e),
            _ => Err(self.type_error("unexpected suspension in eval")),
        }
    }

    // -- string iteration support -------------------------------------------

    pub fn string_iterator_for(&mut self, s: &Value) -> JsResult<Obj> {
        let str_val = match s {
            Value::String(st) => st.clone(),
            _ => return Err(self.type_error("not a string")),
        };
        // build iterator object via the native string iterator
        let iter_fn = self.make_string_iterator_func();
        let r = self.call_value(iter_fn, Value::String(str_val), vec![])?;
        match r {
            Value::Object(o) => Ok(o),
            _ => Err(self.type_error("bad string iterator")),
        }
    }

    pub fn make_string_iterator_func(&mut self) -> Value {
        crate::builtins::string::make_string_iterator_fn(self)
    }
}

impl Default for Context {
    fn default() -> Self {
        Context::new()
    }
}
