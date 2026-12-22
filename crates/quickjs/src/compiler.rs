//! AST → bytecode compilation (mirrors quickjs's js_create_function).

use crate::ast::*;
use crate::bytecode::{ClassField, ClassMeth, ClassTemplate, Const, FuncTemplate, MethKey, MethKind, Op};
use crate::error::JsError;
use crate::value::{JsString, PropKey, Value};
use std::rc::Rc;

/// Compile a whole program (script or module body).
pub fn compile_program(prog: &Program) -> Result<Rc<FuncTemplate>, JsError> {
    // module top-level code supports await (like QuickJS async module wrappers)
    let mut c = FnCompiler::new("<main>".to_string(), prog.is_module, false, false, false);
    // collect top-level decls
    let mut vars = Vec::new();
    let mut funcs: Vec<&FuncDecl> = Vec::new();
    let mut lets = Vec::new();
    collect_var_decls(&prog.body, &mut vars, &mut funcs);
    collect_let_decls(&prog.body, &mut lets);
    // prologue
    for name in &vars {
        if prog.is_module {
            let __ni = c.name_idx(name);
        c.emit(Op::DefVar(__ni));
        } else {
            let __ni = c.name_idx(name);
        c.emit(Op::DefVarGlobal(__ni));
        }
    }
    for name in &lets {
        let __ni = c.name_idx(name);
        c.emit(Op::DefLet(__ni));
    }
    for f in &funcs {
        let idx = c.add_const_func(f, false);
        c.emit(Op::Closure(idx));
        let __ni = c.name_idx(&f.name);
        c.emit(Op::PutVar(__ni));
    }
    // 程序完成值（completion value）：最后一条非函数声明语句若是表达式，
    // 返回其值（对齐原版 eval("1+1") === 2）。Stmt::Expr 正常编译会 Pop，
    // 这里对末条表达式特殊处理：编译后直接 Return，不 Pop。
    let last_idx = prog.body.iter().rposition(|s| {
        !matches!(s, Stmt::Function(_) | Stmt::Empty)
    });
    let mut returned_expr = false;
    for (i, s) in prog.body.iter().enumerate() {
        if matches!(s, Stmt::Function(_)) {
            continue; // hoisted above
        }
        if Some(i) == last_idx {
            if let Stmt::Expr(e) = s {
                c.compile_expr(e)?;
                c.emit(Op::Return);
                returned_expr = true;
                continue;
            }
        }
        c.compile_stmt(s)?;
    }
    if !returned_expr {
        c.emit(Op::ReturnUndef);
    }
    let mut t = c.finish();
    t.is_async = prog.is_module; // module top-level supports await
    Ok(Rc::new(t))
}

/// Compile a function declaration/expression.
pub fn compile_func(
    decl: &FuncDecl,
    self_named_expr: bool,
    is_class_ctor: bool,
    ctor_has_extends: bool,
) -> Rc<FuncTemplate> {
    let mut c = FnCompiler::new(
        decl.name.clone(),
        decl.is_async,
        decl.is_generator,
        false,
        is_class_ctor,
    );
    // hoist function-scoped vars & function decls (before params so slots
    // can be assigned uniformly)
    let mut vars = Vec::new();
    let mut funcs: Vec<&FuncDecl> = Vec::new();
    collect_var_decls(&decl.body.stmts, &mut vars, &mut funcs);
    let mut lets = Vec::new();
    collect_let_decls(&decl.body.stmts, &mut lets);

    // slot assignment: function-scoped names never referenced by nested
    // closures live in Frame::locals (env-chain lookups skipped)
    {
        let mut captured: HashSet<String> = HashSet::new();
        collect_nested_idents(&decl.body.stmts, &mut captured);
        let param_names: Vec<String> = decl
            .params
            .iter()
            .filter_map(|p| match p {
                Pattern::Ident(n) => Some(n.clone()),
                Pattern::Assign(inner, _) => match &**inner {
                    Pattern::Ident(n) => Some(n.clone()),
                    _ => None,
                },
                Pattern::Rest(inner) => match &**inner {
                    Pattern::Ident(n) => Some(n.clone()),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        for name in param_names.iter().chain(vars.iter()).chain(funcs.iter().map(|f| &f.name)) {
            if c.slot_map.contains_key(name) || lets.contains(name) {
                continue;
            }
            if !captured.contains(name) {
                let slot = c.n_slots;
                c.n_slots += 1;
                c.slot_map.insert(name.clone(), slot);
            }
        }
        // params shadowed into slots; also record params as shadow-free
        for name in &param_names {
            c.params.insert(name.clone());
        }
    }
    c.compile_params(&decl.params);
    if uses_arguments(&decl.body.stmts) && !c.is_arrow {
        c.emit(Op::Arguments);
    }
    for name in &vars {
        if !c.params.contains(name) && !c.slot_map.contains_key(name) {
            let __ni = c.name_idx(name);
            c.emit(Op::DefVar(__ni));
        }
    }
    for name in &lets {
        if !c.params.contains(name) && !c.slot_map.contains_key(name) {
            let __ni = c.name_idx(name);
            c.emit(Op::DefLet(__ni));
        }
    }
    for f in &funcs {
        if c.slot_map.contains_key(&f.name) {
            let idx = c.add_const_func(f, false);
            let __ni = c.name_idx(&f.name);
            let slot = c.slot_map[&f.name];
            c.emit(Op::Closure(idx));
            c.emit(Op::PutLocal(slot));
        } else {
            let idx = c.add_const_func(f, false);
            c.emit(Op::Closure(idx));
            let __ni = c.name_idx(&f.name);
            c.emit(Op::PutVar(__ni));
        }
    }
    if is_class_ctor && !ctor_has_extends {
        c.emit(Op::CreateThis);
        c.emit(Op::InitInstanceFields);
    }
    for s in &decl.body.stmts {
        if matches!(s, Stmt::Function(_)) {
            continue;
        }
        if c.compile_stmt(s).is_err() {
            c.emit(Op::Nop);
        }
    }
    c.emit(Op::ReturnUndef);
    let mut t = c.finish();
    t.is_async = decl.is_async;
    t.is_generator = decl.is_generator;
    t.self_named_expr = self_named_expr && !decl.name.is_empty();
    Rc::new(t)
}

struct Target {
    name: Option<String>,
    breaks: Vec<usize>,
    conts: Vec<usize>,
    break_only: bool,
    try_depth: usize,
    env_depth: usize,
    /// continue point recorded by the wrapped loop (for labels on loops)
    continue_pc: usize,
    /// scopes the loop itself keeps open at its continue point (head+periter)
    scope_delta: usize,
}

struct FnCompiler {
    name: String,
    is_async: bool,
    is_generator: bool,
    is_arrow: bool,
    is_class_ctor: bool,
    code: Vec<Op>,
    consts: Vec<Const>,
    names: Vec<String>,
    name_map: std::collections::HashMap<String, u32>,
    str_map: std::collections::HashMap<String, u32>,
    targets: Vec<Target>,
    try_depth: usize,
    env_depth: usize,
    finally_stack: Vec<Vec<Stmt>>,
    params: HashSet<String>,
    /// pc of the innermost loop's continue point
    last_loop_continue: usize,
    /// function-local variable slots: name -> index. Names not captured by
    /// nested closures live in Frame::locals, skipping env-chain lookups.
    slot_map: HashMap<String, u32>,
    n_slots: u32,
    /// names shadowed by open block scopes (let/const/class/catch params)
    shadow_scopes: Vec<HashSet<String>>,
}

use std::collections::{HashMap, HashSet};

impl FnCompiler {
    fn new(
        name: String,
        is_async: bool,
        is_generator: bool,
        is_arrow: bool,
        is_class_ctor: bool,
    ) -> FnCompiler {
        FnCompiler {
            name,
            is_async,
            is_generator,
            is_arrow,
            is_class_ctor,
            code: Vec::new(),
            consts: Vec::new(),
            names: Vec::new(),
            name_map: Default::default(),
            str_map: Default::default(),
            targets: Vec::new(),
            try_depth: 0,
            env_depth: 0,
            finally_stack: Vec::new(),
            params: HashSet::new(),
            last_loop_continue: 0,
            slot_map: HashMap::new(),
            n_slots: 0,
            shadow_scopes: Vec::new(),
        }
    }

    /// Resolve a name to a local slot, unless shadowed by an open block scope.
    fn resolve_slot(&self, name: &str) -> Option<u32> {
        if self.shadow_scopes.iter().any(|s| s.contains(name)) {
            return None;
        }
        self.slot_map.get(name).copied()
    }

    fn push_shadow<I: IntoIterator<Item = String>>(&mut self, names: I) {
        self.shadow_scopes.push(names.into_iter().collect());
    }

    fn pop_shadow(&mut self) {
        self.shadow_scopes.pop();
    }

    /// Emit the binding write for `name`: SetLocal for slot-eligible vars,
    /// InitBinding (env) otherwise. Consumes the stack value.
    fn emit_binding_write(&mut self, name: &str, ni: u32, assign: bool) {
        if let Some(slot) = self.resolve_slot(name) {
            self.emit(Op::PutLocal(slot));
        } else if assign {
            self.emit(Op::PutVar(ni));
        } else {
            self.emit(Op::InitBinding(ni));
        }
    }

    fn emit(&mut self, op: Op) {
        self.code.push(op);
    }

    fn here(&self) -> usize {
        self.code.len()
    }

    fn name_idx(&mut self, s: &str) -> u32 {
        if let Some(i) = self.name_map.get(s) {
            return *i;
        }
        let i = self.names.len() as u32;
        self.names.push(s.to_string());
        self.name_map.insert(s.to_string(), i);
        i
    }

    fn add_const_val(&mut self, v: Value) -> u32 {
        if let Value::String(s) = &v {
            let key = s.to_string_lossy();
            if let Some(i) = self.str_map.get(&key) {
                return *i;
            }
            let i = self.consts.len() as u32;
            self.consts.push(Const::Val(v.clone()));
            self.str_map.insert(key, i);
            return i;
        }
        let i = self.consts.len() as u32;
        self.consts.push(Const::Val(v));
        i
    }

    fn add_const_func(&mut self, f: &FuncDecl, self_named: bool) -> u32 {
        let t = compile_func(f, self_named, false, false);
        let i = self.consts.len() as u32;
        self.consts.push(Const::Func(t));
        i
    }

    fn finish(self) -> FuncTemplate {
        let mut t = FuncTemplate::new(self.name);
        t.code = self.code;
        t.consts = self.consts;
        t.names = self.names.clone();
        // precompute property-key pool (Rc-backed, clone-cheap at runtime)
        t.keys = self
            .names
            .iter()
            .map(|n| PropKey::Str(JsString::from_str(n)))
            .collect();
        t.is_async = self.is_async;
        t.is_generator = self.is_generator;
        t.is_arrow = self.is_arrow;
        t.is_class_ctor = self.is_class_ctor;
        t.n_slots = self.n_slots;
        t
    }

    fn emit_jump(&mut self, op: Op) -> usize {
        let at = self.here();
        self.emit(op);
        at
    }

    fn patch_jump(&mut self, at: usize, target: usize) {
        match &mut self.code[at] {
            Op::Jump(t)
            | Op::JumpIfFalse(t)
            | Op::JumpIfTrue(t)
            | Op::JumpIfNotNullish(t)
            | Op::JumpIfNotUndefined(t)
            | Op::IterNext(t)
            | Op::TryStart(t) => *t = target,
            other => panic!("not a jump: {:?}", other),
        }
    }

    // -- control flow helpers ---------------------------------------------

    fn push_target(&mut self, name: Option<String>, break_only: bool) {
        self.push_target_delta(name, break_only, 0)
    }

    fn push_target_delta(&mut self, name: Option<String>, break_only: bool, scope_delta: usize) {
        self.targets.push(Target {
            name,
            breaks: Vec::new(),
            conts: Vec::new(),
            break_only,
            try_depth: self.try_depth,
            env_depth: self.env_depth,
            continue_pc: usize::MAX,
            scope_delta,
        });
    }

    /// Run `f` with a fresh target pushed; patches breaks/continues after.
    fn with_target<R>(
        &mut self,
        name: Option<String>,
        break_only: bool,
        f: impl FnOnce(&mut FnCompiler, &mut Vec<usize>, &mut Vec<usize>) -> Result<R, JsError>,
    ) -> Result<R, JsError> {
        self.push_target(name, break_only);
        let mut breaks = Vec::new();
        let mut conts = Vec::new();
        let r = f(self, &mut breaks, &mut conts)?;
        let mut t = self.targets.pop().expect("target");
        breaks.extend(t.breaks.drain(..));
        conts.extend(t.conts.drain(..));
        Ok(r)
    }

    fn compile_break(&mut self, label: &Option<String>) -> Result<(), JsError> {
        let idx = self
            .find_target(label, false)
            .ok_or_else(|| JsError::syntax("illegal break statement"))?;
        let td = self.targets[idx].try_depth;
        let ed = self.targets[idx].env_depth;
        for _ in 0..(self.try_depth - td) {
            self.emit(Op::TryEnd);
        }
        for _ in 0..(self.env_depth - ed) {
            self.emit(Op::PopScope);
        }
        self.compile_pending_finallys();
        self.emit(Op::Jump(0));
        let patch = self.here() - 1;
        self.targets[idx].breaks.push(patch);
        Ok(())
    }

    fn compile_continue(&mut self, label: &Option<String>) -> Result<(), JsError> {
        let mut idx = None;
        for i in (0..self.targets.len()).rev() {
            let t = &self.targets[i];
            let matches = match label {
                Some(l) => t.name.as_deref() == Some(l.as_str()),
                None => t.name.is_none() && !t.break_only,
            };
            if matches {
                idx = Some(i);
                break;
            }
        }
        let idx = idx.ok_or_else(|| JsError::syntax("illegal continue statement"))?;
        // the loop that owns this continue: for a labeled continue it is the
        // anonymous loop target sitting directly above the labeled one
        let loop_idx = if self.targets[idx].name.is_some() {
            idx + 1
        } else {
            idx
        };
        if loop_idx >= self.targets.len() {
            return Err(JsError::syntax("illegal continue statement"));
        }
        let td = self.targets[loop_idx].try_depth;
        let cont_ed = self.targets[loop_idx].env_depth + self.targets[loop_idx].scope_delta;
        for _ in 0..(self.try_depth - td) {
            self.emit(Op::TryEnd);
        }
        for _ in 0..(self.env_depth.saturating_sub(cont_ed)) {
            self.emit(Op::PopScope);
        }
        self.compile_pending_finallys();
        self.emit(Op::Jump(0));
        let patch = self.here() - 1;
        self.targets[idx].conts.push(patch);
        Ok(())
    }

    fn find_target(&self, label: &Option<String>, _for_break: bool) -> Option<usize> {
        for i in (0..self.targets.len()).rev() {
            let t = &self.targets[i];
            let matches = match label {
                Some(l) => t.name.as_deref() == Some(l.as_str()),
                None => t.name.is_none(),
            };
            if matches {
                return Some(i);
            }
        }
        None
    }

    fn compile_pending_finallys(&mut self) {
        let blocks = std::mem::take(&mut self.finally_stack);
        for b in &blocks {
            for s in b {
                let _ = self.compile_stmt(s);
            }
        }
        self.finally_stack = blocks;
    }

    // -- patterns ------------------------------------------------------------

    /// Compile a binding pattern. Expects the source value on the stack.
    /// `assign` mode: idents are assigned to existing bindings (PutVar).
    /// Array/Object patterns consume the source value; Ident/Assign keep
    /// the caller's contract of consuming it.
    fn compile_pattern(&mut self, pat: &Pattern, assign: bool) -> Result<(), JsError> {
        match pat {
            Pattern::Ident(name) => {
                let __ni = self.name_idx(name);
                if let Some(slot) = self.resolve_slot(name) {
                    self.emit(Op::PutLocal(slot));
                } else if assign {
                    self.emit(Op::PutVar(__ni));
                } else {
                    self.emit(Op::InitBinding(__ni));
                }
            }
            Pattern::Assign(inner, init) => {
                self.emit(Op::Dup);
                let j = self.emit_jump(Op::JumpIfNotUndefined(0));
                self.emit(Op::Pop);
                self.compile_expr(init)?;
                let after = self.here();
                self.patch_jump(j, after);
                self.compile_pattern(inner, assign)?;
            }
            Pattern::Array(elems, rest) => {
                self.emit(Op::GetIter);
                let mut dones = Vec::new();
                for el in elems {
                    let done = self.emit_jump(Op::IterNext(0));
                    dones.push(done);
                    match el {
                        None => {
                            self.emit(Op::Pop); // hole: discard value
                        }
                        Some(p) => self.compile_pattern(p, assign)?,
                    }
                }
                if let Some(r) = rest {
                    self.emit(Op::IterRest);
                    self.compile_pattern(r, assign)?;
                    let end = self.emit_jump(Op::Jump(0));
                    // done path for exhausted iterators
                    let stub = self.here();
                    self.emit(Op::IterEnd);
                    self.emit(Op::Pop); // done value
                    let real_end = self.here();
                    self.patch_jump(end, real_end);
                    for d in dones {
                        self.patch_jump(d, stub);
                    }
                } else {
                    // drain any remaining elements, then close the iterator
                    let drain_loop = self.here();
                    let drain_done = self.emit_jump(Op::IterNext(0));
                    self.emit(Op::Pop); // discard leftover value
                    self.emit(Op::Jump(drain_loop));
                    let stub = self.here();
                    self.emit(Op::IterEnd);
                    self.emit(Op::Pop); // done value
                    self.patch_jump(drain_done, stub);
                    for d in dones {
                        self.patch_jump(d, stub);
                    }
                }
            }
            Pattern::Object(props, rest) => {
                let mut keys = Vec::new();
                for p in props {
                    match &p.key {
                        PatPropKey::Shorthand(s) | PatPropKey::Static(s) => {
                            keys.push(s.clone());
                            self.emit(Op::Dup);
                            let __ni = self.name_idx(s);
        self.emit(Op::GetProp(__ni));
                        }
                        PatPropKey::Computed(e) => {
                            // evaluate the key from a copy of the source
                            self.emit(Op::Dup);
                            self.compile_expr(e)?;
                            self.emit(Op::Dup2);
                            self.emit(Op::GetElem);
                            // stack: [src, key, val] — key leaks; acceptable
                            // cleanup after binding
                            self.compile_pattern(&p.value, assign)?;
                            self.emit(Op::Swap);
                            self.emit(Op::Pop); // drop key
                            continue;
                        }
                    }
                    self.compile_pattern(&p.value, assign)?;
                }
                if let Some(r) = rest {
                    self.emit(Op::Dup);
                    self.emit(Op::ObjRest(keys));
                    self.compile_pattern(r, assign)?;
                }
                self.emit(Op::Pop); // consume source
            }
            Pattern::Rest(inner) => {
                self.compile_pattern(inner, assign)?;
            }
        }
        Ok(())
    }

    // -- params ----------------------------------------------------------------

    fn compile_params(&mut self, params: &[Pattern]) {
        let mut rest_seen = false;
        for (i, p) in params.iter().enumerate() {
            match p {
                Pattern::Ident(name) => {
                    self.params.insert(name.clone());
                    self.emit(Op::GetArg(i as u32));
                    if let Some(slot) = self.resolve_slot(name) {
                        self.emit(Op::PutLocal(slot));
                    } else {
                        let __ni = self.name_idx(name);
        self.emit(Op::InitBinding(__ni));
                    }
                }
                Pattern::Assign(inner, init) => {
                    if let Pattern::Ident(name) = &**inner {
                        self.params.insert(name.clone());
                        self.emit(Op::GetArg(i as u32));
                        self.emit(Op::Dup);
                        let j = self.emit_jump(Op::JumpIfNotUndefined(0));
                        self.emit(Op::Pop);
                        if self.compile_expr(init).is_err() {
                            self.emit(Op::PushUndefined);
                        }
                        let after = self.here();
                        self.patch_jump(j, after);
                        if let Some(slot) = self.resolve_slot(name) {
                            self.emit(Op::PutLocal(slot));
                        } else {
                            let __ni = self.name_idx(name);
        self.emit(Op::InitBinding(__ni));
                        }
                    } else {
                        self.emit(Op::GetArg(i as u32));
                        self.emit(Op::Dup);
                        let j = self.emit_jump(Op::JumpIfNotUndefined(0));
                        self.emit(Op::Pop);
                        if self.compile_expr(init).is_err() {
                            self.emit(Op::PushUndefined);
                        }
                        let after = self.here();
                        self.patch_jump(j, after);
                        let p2 = (**inner).clone();
                        let _ = self.compile_pattern(&p2, false);
                    }
                }
                Pattern::Array(..) | Pattern::Object(..) => {
                    let p2 = p.clone();
                    self.emit(Op::GetArg(i as u32));
                    let _ = self.compile_pattern(&p2, false);
                }
                Pattern::Rest(inner) => {
                    rest_seen = true;
                    self.emit(Op::GetRestArgs(i as u32));
                    if let Pattern::Ident(name) = &**inner {
                        self.params.insert(name.clone());
                        if let Some(slot) = self.resolve_slot(name) {
                            self.emit(Op::PutLocal(slot));
                        } else {
                            let __ni = self.name_idx(name);
        self.emit(Op::InitBinding(__ni));
                        }
                    }
                }
            }
        }
    }

    // -- statements ---------------------------------------------------------

    fn compile_stmts(&mut self, stmts: &[Stmt]) -> Result<(), JsError> {
        for s in stmts {
            self.compile_stmt(s)?;
        }
        Ok(())
    }

    fn compile_stmt(&mut self, s: &Stmt) -> Result<(), JsError> {
        match s {
            Stmt::Empty | Stmt::Debugger => self.emit(Op::Nop),
            Stmt::Expr(e) => {
                self.compile_expr(e)?;
                self.emit(Op::Pop);
            }
            Stmt::Var(kind, decls) => {
                for d in decls {
                    match &d.init {
                        Some(e) => {
                            self.compile_expr(e)?;
                            self.compile_pattern(&d.pattern, false)?;
                        }
                        None => {
                            if !matches!(kind, VarKind::Var) {
                                self.emit(Op::PushUndefined);
                                self.compile_pattern(&d.pattern, false)?;
                            }
                        }
                    }
                }
            }
            Stmt::Block(stmts) => self.compile_block(stmts)?,
            Stmt::If(test, cons, alt) => {
                self.compile_expr(test)?;
                let j = self.emit_jump(Op::JumpIfFalse(0));
                self.compile_stmt(cons)?;
                if let Some(a) = alt {
                    let j2 = self.emit_jump(Op::Jump(0));
                    let after = self.here();
                    self.patch_jump(j, after);
                    self.compile_stmt(a)?;
                    let end = self.here();
                    self.patch_jump(j2, end);
                } else {
                    let end = self.here();
                    self.patch_jump(j, end);
                }
            }
            Stmt::While(test, body) => {
                self.push_target(None, false);
                let l = self.here();
                self.last_loop_continue = l;
                self.compile_expr(test)?;
                let j = self.emit_jump(Op::JumpIfFalse(0));
                self.compile_stmt(body)?;
                let conts = self.take_conts();
                self.emit(Op::Jump(l));
                let end = self.here();
                self.patch_jump(j, end);
                let mut t = self.targets.pop().expect("target");
                if let Some(labeled) = self.targets.last_mut() {
                    if labeled.name.is_some() {
                        labeled.continue_pc = l;
                    }
                }
                for p in t.breaks.drain(..) {
                    self.patch_jump(p, end);
                }
                for p in conts {
                    self.patch_jump(p, l);
                }
            }
            Stmt::DoWhile(body, test) => {
                self.push_target(None, false);
                let l = self.here();
                self.compile_stmt(body)?;
                let l1 = self.here(); // continue target: the test
                self.last_loop_continue = l1;
                self.compile_expr(test)?;
                let j = self.emit_jump(Op::JumpIfTrue(0));
                let end = self.here();
                self.patch_jump(j, l);
                let mut t = self.targets.pop().expect("target");
                if let Some(labeled) = self.targets.last_mut() {
                    if labeled.name.is_some() {
                        labeled.continue_pc = l1;
                    }
                }
                for p in t.breaks.drain(..) {
                    self.patch_jump(p, end);
                }
                for p in t.conts.drain(..) {
                    self.patch_jump(p, l1);
                }
            }
            Stmt::For {
                init,
                test,
                update,
                body,
            } => self.compile_for(init.as_ref(), test.as_ref(), update.as_ref(), body)?,
            Stmt::ForInOf { head, body } => self.compile_for_in_of(head, body)?,
            Stmt::Return(e) => {
                match e {
                    Some(e) => self.compile_expr(e)?,
                    None => self.emit(Op::PushUndefined),
                }
                self.compile_pending_finallys();
                self.emit(Op::Return);
            }
            Stmt::Break(label) => self.compile_break(label)?,
            Stmt::Continue(label) => self.compile_continue(label)?,
            Stmt::Labeled(name, body) => {
                let saved_cont = self.last_loop_continue;
                self.push_target(Some(name.clone()), false);
                let r = self.compile_stmt(body);
                let t = self.targets.pop().expect("target");
                let end = self.here();
                for p in t.breaks {
                    self.patch_jump(p, end);
                }
                // labeled continue: the wrapped loop recorded its continue
                // point on this target when it popped
                for p in t.conts {
                    if t.continue_pc != usize::MAX {
                        self.patch_jump(p, t.continue_pc);
                    }
                }
                self.last_loop_continue = saved_cont;
                r?;
            }
            Stmt::Switch(disc, cases) => {
                self.compile_expr(disc)?;
                self.push_target(None, true);
                let mut case_jumps = Vec::new();
                let mut default_idx = None;
                for (i, c) in cases.iter().enumerate() {
                    match &c.test {
                        Some(test) => {
                            self.emit(Op::Dup);
                            self.compile_expr(test)?;
                            self.emit(Op::StrictEq);
                            let j = self.emit_jump(Op::JumpIfTrue(0));
                            case_jumps.push((i, j));
                        }
                        None => default_idx = Some(i),
                    }
                }
                self.emit(Op::Pop);
                let nomatch = self.emit_jump(Op::Jump(0));
                let mut body_positions = Vec::new();
                for c in cases {
                    body_positions.push(self.here());
                    self.compile_stmts(&c.body)?;
                }
                let end = self.here();
                for (i, j) in case_jumps {
                    self.patch_jump(j, body_positions[i]);
                }
                let no_match = match default_idx {
                    Some(i) => body_positions[i],
                    None => end,
                };
                self.patch_jump(nomatch, no_match);
                let mut t = self.targets.pop().expect("target");
                for p in t.breaks.drain(..) {
                    self.patch_jump(p, end);
                }
            }
            Stmt::Throw(e) => {
                self.compile_expr(e)?;
                self.emit(Op::Throw);
            }
            Stmt::Try {
                block,
                catch_param,
                catch_block,
                finally_block,
            } => self.compile_try(block, catch_param, catch_block, finally_block)?,
            Stmt::Function(f) => {
                // non-hoisted context (if body etc.)
                let idx = self.add_const_func(f, false);
                self.emit(Op::Closure(idx));
                let __ni = self.name_idx(&f.name);
        self.emit(Op::PutVar(__ni));
            }
            Stmt::Class(c) => {
                let idx = self.compile_class(c);
                match &c.extends {
                    Some(e) => self.compile_expr(e)?,
                    None => self.emit(Op::PushUndefined),
                }
                self.emit(Op::MakeClass(idx));
                if let Some(name) = &c.name {
                    let __ni = self.name_idx(name);
        self.emit(Op::InitBinding(__ni));
                } else {
                    self.emit(Op::Pop);
                }
            }
        }
        Ok(())
    }

    fn take_conts(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.targets.last_mut().expect("target").conts)
    }

    fn compile_block(&mut self, stmts: &[Stmt]) -> Result<(), JsError> {
        let mut lets = Vec::new();
        for s in stmts {
            match s {
                Stmt::Var(VarKind::Let, ds) | Stmt::Var(VarKind::Const, ds) => {
                    for d in ds {
                        if let Pattern::Ident(n) = &d.pattern {
                            lets.push(n.clone());
                        }
                    }
                }
                Stmt::Class(c) => {
                    if let Some(n) = &c.name {
                        lets.push(n.clone());
                    }
                }
                _ => {}
            }
        }
        let needs_scope = !lets.is_empty();
        if needs_scope {
            self.emit(Op::PushScope);
            self.env_depth += 1;
            self.push_shadow(lets.iter().cloned());
            for n in &lets {
                let __ni = self.name_idx(n);
        self.emit(Op::DefLet(__ni));
            }
        }
        self.compile_stmts(stmts)?;
        if needs_scope {
            self.emit(Op::PopScope);
            self.env_depth -= 1;
            self.pop_shadow();
        }
        Ok(())
    }

    fn compile_for(
        &mut self,
        init: Option<&ForHead>,
        test: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
    ) -> Result<(), JsError> {
        // head
        let mut let_name: Option<String> = None;
        let mut head_scoped = false;
        match init {
            Some(ForHead::LetConst(kind, ds)) => {
                // legacy variant — treated like Var
                for d in ds {
                    if let Some(e) = &d.init {
                        self.compile_expr(e)?;
                        self.emit(Op::Pop);
                    }
                }
                let _ = kind;
            }
            Some(ForHead::Var(kind, ds)) => {
                let is_let = matches!(kind, VarKind::Let);
                if is_let {
                    self.emit(Op::PushScope);
                    self.env_depth += 1;
                    head_scoped = true;
                    let mut names = Vec::new();
                    for d in ds {
                        if let Pattern::Ident(n) = &d.pattern {
                            let __ni = self.name_idx(n);
        self.emit(Op::DefLet(__ni));
                            names.push(n.clone());
                        }
                    }
                    self.push_shadow(names);
                }
                for d in ds {
                    match &d.init {
                        Some(e) => {
                            self.compile_expr(e)?;
                            self.compile_pattern(&d.pattern, false)?;
                        }
                        None => {
                            if !matches!(kind, VarKind::Var) {
                                self.emit(Op::PushUndefined);
                                self.compile_pattern(&d.pattern, false)?;
                            }
                        }
                    }
                }
                if is_let && ds.len() == 1 {
                    if let Pattern::Ident(n) = &ds[0].pattern {
                        let_name = Some(n.clone());
                    }
                }
            }
            Some(ForHead::Expr(e)) => {
                self.compile_expr(e)?;
                self.emit(Op::Pop);
            }
            None => {}
        }

        let scope_delta = if let_name.is_some() { 2 } else { 0 };
        self.push_target_delta(None, false, scope_delta);
        let l0 = self.here();
        self.last_loop_continue = l0;
        if let_name.is_some() {
            // per-iteration copy: read from the head scope BEFORE pushing
            // the new scope (which would shadow it with a TDZ binding)
            let __ni = self.name_idx(let_name.as_ref().unwrap());
            self.emit(Op::GetVar(__ni));
            self.emit(Op::PushScope);
            self.env_depth += 1;
            self.emit(Op::DefLet(__ni));
            self.emit(Op::InitBinding(__ni));
        }
        let test_jump = match test {
            Some(t) => {
                self.compile_expr(t)?;
                self.emit_jump(Op::JumpIfFalse(0))
            }
            None => usize::MAX,
        };
        self.compile_stmt(body)?;
        let l1 = self.here(); // continue target
        self.last_loop_continue = l1;
        let conts = self.take_conts();
        if let Some(u) = update {
            self.compile_expr(u)?;
            self.emit(Op::Pop);
        }
        if let_name.is_some() {
            // propagate updated value to the head scope, drop iter scope
            let __ni = self.name_idx(let_name.as_ref().unwrap());
            self.emit(Op::GetVar(__ni));
            let __ni = self.name_idx(let_name.as_ref().unwrap());
            self.emit(Op::PutVarOuter(__ni));
            self.emit(Op::PopScope);
            self.env_depth -= 1;
        }
        self.emit(Op::Jump(l0));
        let end = self.here();
        if test_jump != usize::MAX {
            self.patch_jump(test_jump, end);
        }
        let mut t = self.targets.pop().expect("target");
        if let Some(labeled) = self.targets.last_mut() {
            if labeled.name.is_some() {
                labeled.continue_pc = l1;
            }
        }
        for p in t.breaks.drain(..) {
            self.patch_jump(p, end);
        }
        for p in conts {
            self.patch_jump(p, l1);
        }
        if head_scoped {
            self.emit(Op::PopScope);
            self.env_depth -= 1;
            self.pop_shadow();
        }
        Ok(())
    }

    fn compile_for_in_of(&mut self, head: &ForInOfHead, body: &Stmt) -> Result<(), JsError> {
        match head {
            ForInOfHead::Decl(kind, pattern, expr, is_await, is_in) => {
                if *is_await {
                    return Err(JsError::syntax("for await...of not supported"));
                }
                let is_lexical = matches!(kind, VarKind::Let | VarKind::Const);
                self.compile_expr(expr)?;
                if *is_in {
                    self.emit(Op::ForInKeys);
                }
                self.emit(Op::GetIter);
                let scope_delta = if is_lexical { 1 } else { 0 };
                self.push_target_delta(None, false, scope_delta);
                let l0 = self.here();
                self.last_loop_continue = l0;
                let done = self.emit_jump(Op::IterNext(0));
                if is_lexical {
                    self.emit(Op::PushScope);
                    self.env_depth += 1;
                    let mut names = Vec::new();
                    if let Pattern::Ident(n) = pattern {
                        let __ni = self.name_idx(n);
        self.emit(Op::DefLet(__ni));
                        names.push(n.clone());
                    } else {
                        // pattern idents declared in per-iter scope
                        let mut names2 = Vec::new();
                        collect_pat_idents(pattern, &mut names2);
                        for n in &names2 {
                            let __ni = self.name_idx(n);
        self.emit(Op::DefLet(__ni));
                            names.push(n.clone());
                        }
                    }
                    self.push_shadow(names);
                }
                self.compile_pattern(pattern, false)?;
                self.compile_stmt(body)?;
                let l1 = self.here();
                self.last_loop_continue = l1;
                if is_lexical {
                    self.emit(Op::PopScope);
                    self.env_depth -= 1;
                    self.pop_shadow();
                }
                self.emit(Op::Jump(l0));
                let stub = self.here(); // done path & break target
                self.patch_jump(done, stub);
                self.emit(Op::IterEnd);
                self.emit(Op::Pop);
                let end = self.here();
                let mut t = self.targets.pop().expect("target");
                if let Some(labeled) = self.targets.last_mut() {
                    if labeled.name.is_some() {
                        labeled.continue_pc = l1;
                    }
                }
                for p in t.breaks.drain(..) {
                    self.patch_jump(p, stub);
                }
                for p in t.conts.drain(..) {
                    self.patch_jump(p, l1);
                }
                // final end (fall-through)
                let _ = end;
            }
            ForInOfHead::Expr(pattern, expr, is_in) => {
                self.compile_expr(expr)?;
                if *is_in {
                    self.emit(Op::ForInKeys);
                }
                self.emit(Op::GetIter);
                self.push_target(None, false);
                let l0 = self.here();
                self.last_loop_continue = l0;
                let done = self.emit_jump(Op::IterNext(0));
                self.compile_pattern(pattern, true)?;
                self.compile_stmt(body)?;
                let l1 = self.here();
                self.last_loop_continue = l1;
                self.emit(Op::Jump(l0));
                let stub = self.here();
                self.patch_jump(done, stub);
                self.emit(Op::IterEnd);
                self.emit(Op::Pop);
                let end = self.here();
                let mut t = self.targets.pop().expect("target");
                if let Some(labeled) = self.targets.last_mut() {
                    if labeled.name.is_some() {
                        labeled.continue_pc = l1;
                    }
                }
                for p in t.breaks.drain(..) {
                    self.patch_jump(p, stub);
                }
                for p in t.conts.drain(..) {
                    self.patch_jump(p, l1);
                }
                let _ = end;
            }
        }
        Ok(())
    }

    // -- try ----------------------------------------------------------------

    fn compile_try(
        &mut self,
        block: &[Stmt],
        catch_param: &Option<Pattern>,
        catch_block: &Option<Vec<Stmt>>,
        finally_block: &Option<Vec<Stmt>>,
    ) -> Result<(), JsError> {
        let has_catch = catch_block.is_some();
        let has_finally = finally_block.is_some();

        let unwind = if has_finally {
            let j = self.emit_jump(Op::TryStart(0));
            self.try_depth += 1;
            Some(j)
        } else {
            None
        };
        let catchj = if has_catch {
            let j = self.emit_jump(Op::TryStart(0));
            self.try_depth += 1;
            Some(j)
        } else {
            None
        };

        if let Some(f) = finally_block {
            self.finally_stack.push(f.clone());
        }
        let r = self.compile_stmts(block);
        if has_catch {
            self.emit(Op::TryEnd);
            self.try_depth -= 1;
            let to_fin = self.emit_jump(Op::Jump(0));
            // catch handler
            let catch_pc = self.here();
            if let Some(j) = catchj {
                self.patch_jump(j, catch_pc);
            }
            match catch_param {
                Some(Pattern::Ident(name)) => {
                    self.emit(Op::PushScope);
                    self.env_depth += 1;
                    let __ni = self.name_idx(name);
        self.emit(Op::CatchBind(__ni));
                    self.push_shadow([name.clone()]);
                }
                Some(p) => {
                    self.emit(Op::PushScope);
                    self.env_depth += 1;
                    let __ni = self.name_idx("__catch");
        self.emit(Op::CatchBind(__ni));
                    self.push_shadow([String::from("__catch")]);
                    let __ni = self.name_idx("__catch");
        self.emit(Op::GetVar(__ni));
                    let p2 = (*p).clone();
                    let _ = self.compile_pattern(&p2, true);
                }
                None => {
                    self.emit(Op::Pop);
                }
            }
            let rc = self.compile_stmts(catch_block.as_ref().unwrap());
            if catch_param.is_some() {
                self.emit(Op::PopScope);
                self.env_depth -= 1;
                self.pop_shadow();
            }
            r?;
            rc?;
            let fin_normal = self.here();
            self.patch_jump(to_fin, fin_normal);
        }

        if let Some(f) = finally_block {
            self.finally_stack.pop();
            // normal completion path
            let fin_normal = self.here();
            self.emit(Op::TryEnd);
            self.try_depth -= 1;
            for s in f {
                self.compile_stmt(s)?;
            }
            let j_end = self.emit_jump(Op::Jump(0));
            // unwind path: [exception] on stack
            let unwind_pc = self.here();
            for s in f {
                self.compile_stmt(s)?;
            }
            self.emit(Op::Throw); // rethrow
            let real_end = self.here();
            self.patch_jump(j_end, real_end);
            if let Some(j) = unwind {
                self.patch_jump(j, unwind_pc);
            }
            let _ = fin_normal;
        } else if !has_catch {
            // unreachable: parser requires one of catch/finally
        }
        Ok(())
    }

    // -- expressions -----------------------------------------------------------

    fn compile_expr(&mut self, e: &Expr) -> Result<(), JsError> {
        match e {
            Expr::Ident(name) => {
                if name == "__super__" {
                    return Err(JsError::syntax("'super' must be called or accessed"));
                }
                if name == "arguments" && !self.is_arrow {
                    self.emit(Op::Arguments);
                } else if name == "new.target" {
                    self.emit(Op::PushNewTarget);
                } else if name == "import.meta" {
                    self.emit(Op::PushUndefined);
                } else if let Some(slot) = self.resolve_slot(name) {
                    self.emit(Op::GetLocal(slot));
                } else {
                    let __ni = self.name_idx(name);
                    self.emit(Op::GetVar(__ni));
                }
            }
            Expr::This => self.emit(Op::PushThis),
            Expr::Number(n) => {
                let i = self.add_const_val(Value::Number(*n));
                self.emit(Op::PushConst(i));
            }
            Expr::String(s) => {
                let i = self.add_const_val(Value::String(s.clone()));
                self.emit(Op::PushConst(i));
            }
            Expr::Bool(b) => self.emit(if *b { Op::PushTrue } else { Op::PushFalse }),
            Expr::Null => self.emit(Op::PushNull),
            Expr::Regex { pattern, flags } => {
                let i1 = self.add_const_val(Value::String(JsString::from_str(pattern)));
                let i2 = self.add_const_val(Value::String(JsString::from_str(flags)));
                self.emit(Op::RegExp(i1, i2));
            }
            Expr::Template(parts) => {
                for p in parts {
                    match p {
                        TplPart::Lit(s) => {
                            let i = self.add_const_val(Value::String(s.clone()));
                            self.emit(Op::PushConst(i));
                        }
                        TplPart::Expr(e) => self.compile_expr(e)?,
                    }
                }
                self.emit(Op::TemplateJoin(parts.len() as u32));
            }
            Expr::TaggedTemplate { tag, parts } => {
                self.compile_expr(tag)?;
                self.emit(Op::NewArray);
                for p in parts {
                    match p {
                        TplPart::Lit(s) => {
                            let i = self.add_const_val(Value::String(s.clone()));
                            self.emit(Op::PushConst(i));
                            self.emit(Op::ArrayPush);
                        }
                        TplPart::Expr(e) => {
                            self.compile_expr(e)?;
                            self.emit(Op::ArrayPush);
                        }
                    }
                }
                self.emit(Op::Dup);
                self.emit(Op::PushUndefined);
                self.emit(Op::Call(1));
                // NOTE: raw property is approximated with the cooked string
            }
            Expr::Array(elems) => {
                self.emit(Op::NewArray);
                for el in elems {
                    match el {
                        None => self.emit(Op::ArrayHole),
                        Some(Expr::Spread(inner)) => {
                            self.compile_expr(inner)?;
                            self.emit(Op::ArrayPushSpread);
                        }
                        Some(el) => {
                            self.compile_expr(el)?;
                            self.emit(Op::ArrayPush);
                        }
                    }
                }
            }
            Expr::Object(props) => {
                self.emit(Op::NewObject);
                for p in props {
                    match p.kind {
                        PropKind::Spread => {
                            self.compile_expr(&p.value)?;
                            self.emit(Op::ObjSpread);
                        }
                        PropKind::Getter => {
                            if let Expr::Function(f) = &p.value {
                                let idx = self.add_const_func(f, false);
                                self.emit(Op::Closure(idx));
                                let k = self.static_key_name(&p.key)?;
                                let __ni = self.name_idx(&k);
        self.emit(Op::SetPropGetter(__ni));
                            }
                        }
                        PropKind::Setter => {
                            if let Expr::Function(f) = &p.value {
                                let idx = self.add_const_func(f, false);
                                self.emit(Op::Closure(idx));
                                let k = self.static_key_name(&p.key)?;
                                let __ni = self.name_idx(&k);
        self.emit(Op::SetPropSetter(__ni));
                            }
                        }
                        _ => {
                            if let PropKeyInfo::Computed(ke) = &p.key {
                                self.compile_expr(ke)?;
                            }
                            self.compile_expr(&p.value)?;
                            match &p.key {
                                PropKeyInfo::Computed(_) => self.emit(Op::SetPropComputed),
                                other => {
                                    let k = self.static_key_name(other)?;
                                    let __ni = self.name_idx(&k);
        self.emit(Op::SetPropByName(__ni));
                                }
                            }
                        }
                    }
                }
            }
            Expr::Function(f) => {
                if !f.name.is_empty() {
                    let idx = self.add_const_func(f, true);
                    self.emit(Op::ClosureNamed(idx));
                } else {
                    let idx = self.add_const_func(f, false);
                    self.emit(Op::Closure(idx));
                }
            }
            Expr::Arrow { params, body, is_async } => {
                let mut c = FnCompiler::new(String::new(), *is_async, false, true, false);
                c.compile_params(params);
                let body_stmts: Vec<Stmt> = match &**body {
                    ArrowBody::Expr(e) => vec![Stmt::Return(Some((**e).clone()))],
                    ArrowBody::Stmts(ss) => ss.clone(),
                };
                // hoist function-scoped decls (same prologue as normal funcs)
                let mut vars = Vec::new();
                let mut funcs: Vec<&FuncDecl> = Vec::new();
                collect_var_decls(&body_stmts, &mut vars, &mut funcs);
                for name in &vars {
                    let __ni = c.name_idx(name);
                    c.emit(Op::DefVar(__ni));
                }
                let mut lets = Vec::new();
                collect_let_decls(&body_stmts, &mut lets);
                for name in &lets {
                    let __ni = c.name_idx(name);
                    c.emit(Op::DefLet(__ni));
                }
                for f in &funcs {
                    let idx = c.add_const_func(f, false);
                    let __ni = c.name_idx(&f.name);
                    c.emit(Op::Closure(idx));
                    c.emit(Op::PutVar(__ni));
                }
                for s in &body_stmts {
                    if matches!(s, Stmt::Function(_)) {
                        continue;
                    }
                    c.compile_stmt(s)?;
                }
                c.emit(Op::ReturnUndef);
                let t = c.finish();
                let idx = {
                    let i = self.consts.len() as u32;
                    self.consts.push(Const::Func(Rc::new(t)));
                    i
                };
                self.emit(Op::Closure(idx));
            }
            Expr::Class(c) => {
                let idx = self.compile_class(c);
                match &c.extends {
                    Some(e) => self.compile_expr(e)?,
                    None => self.emit(Op::PushUndefined),
                }
                self.emit(Op::MakeClass(idx));
                if let Some(name) = &c.name {
                    let __ni = self.name_idx(name);
        self.emit(Op::DefLet(__ni));
                    self.emit(Op::Dup);
                    let __ni = self.name_idx(name);
        self.emit(Op::InitBinding(__ni));
                } else {
                    // anonymous class expression: keep single value on stack
                }
            }
            Expr::New(callee, args) => {
                self.compile_expr(callee)?;
                let has_spread = args.iter().any(|a| matches!(a, Arg::Spread(_)));
                if has_spread {
                    self.emit(Op::InitArgs);
                    for a in args {
                        match a {
                            Arg::Normal(e) => {
                                self.compile_expr(e)?;
                                self.emit(Op::Arg);
                            }
                            Arg::Spread(e) => {
                                self.compile_expr(e)?;
                                self.emit(Op::ArgSpread);
                            }
                        }
                    }
                    self.emit(Op::NewArgs);
                } else {
                    for a in args {
                        if let Arg::Normal(e) = a {
                            self.compile_expr(e)?;
                        }
                    }
                    self.emit(Op::New(args.len() as u32));
                }
            }
            Expr::Call { callee, args, optional } => {
                if let Expr::Ident(name) = &**callee {
                    if name == "__super__" {
                        for a in args {
                            if let Arg::Normal(e) = a {
                                self.compile_expr(e)?;
                            }
                        }
                        self.emit(Op::SuperCall(args.len() as u32));
                        return Ok(());
                    }
                }
                // super.method(...) — this = current frame's this
                if let Expr::Member { obj, prop, .. } = &**callee {
                    if matches!(&**obj, Expr::Ident(n) if n == "__super__") {
                        if let MemberProp::Ident(pname) = prop {
                            let __ni = self.name_idx(pname);
                            self.emit(Op::PushThis);
                            self.emit(Op::GetSuperProp(__ni));
                            let has_spread = args.iter().any(|a| matches!(a, Arg::Spread(_)));
                            if has_spread {
                                self.emit(Op::InitArgs);
                                for a in args {
                                    match a {
                                        Arg::Normal(e) => {
                                            self.compile_expr(e)?;
                                            self.emit(Op::Arg);
                                        }
                                        Arg::Spread(e) => {
                                            self.compile_expr(e)?;
                                            self.emit(Op::ArgSpread);
                                        }
                                    }
                                }
                                self.emit(Op::CallMethodArgs);
                            } else {
                                for a in args {
                                    if let Arg::Normal(e) = a {
                                        self.compile_expr(e)?;
                                    }
                                }
                                self.emit(Op::CallMethod(args.len() as u32));
                            }
                            return Ok(());
                        }
                    }
                }
                match &**callee {
                    Expr::Member { obj, prop, optional: mopt } => {
                        let opt = *mopt || *optional;
                        self.compile_expr(obj)?;
                        match prop {
                            MemberProp::Ident(name) => {
                                if opt {
                                    let __ni = self.name_idx(name);
        self.emit(Op::Dup);
        self.emit(Op::GetPropOpt(__ni));
                                } else {
                                    let __ni = self.name_idx(name);
        self.emit(Op::Dup);
        self.emit(Op::GetProp(__ni));
                                }
                            }
                            MemberProp::Computed(ke) => {
                                self.compile_expr(ke)?;
                                self.emit(Op::Dup2);
                                if opt {
                                    self.emit(Op::GetElemOpt);
                                } else {
                                    self.emit(Op::GetElem);
                                }
                                // drop the key, keep [this, fn]
                                self.emit(Op::Swap);
                                self.emit(Op::Pop);
                            }
                            MemberProp::Private(name) => {
                                let __ni = self.name_idx(&format!("#{}", name));
            self.emit(Op::Dup);
            self.emit(Op::GetProp(__ni));
                            }
                        }
                        let has_spread = args.iter().any(|a| matches!(a, Arg::Spread(_)));
                        if has_spread {
                            self.emit(Op::InitArgs);
                            for a in args {
                                match a {
                                    Arg::Normal(e) => {
                                        self.compile_expr(e)?;
                                        self.emit(Op::Arg);
                                    }
                                    Arg::Spread(e) => {
                                        self.compile_expr(e)?;
                                        self.emit(Op::ArgSpread);
                                    }
                                }
                            }
                            self.emit(if opt {
                                Op::CallMethodArgsOpt
                            } else {
                                Op::CallMethodArgs
                            });
                        } else {
                            for a in args {
                                if let Arg::Normal(e) = a {
                                    self.compile_expr(e)?;
                                }
                            }
                            self.emit(if opt {
                                Op::CallMethodOpt(args.len() as u32)
                            } else {
                                Op::CallMethod(args.len() as u32)
                            });
                        }
                    }
                    _ => {
                        self.compile_expr(callee)?;
                        let has_spread = args.iter().any(|a| matches!(a, Arg::Spread(_)));
                        if has_spread {
                            self.emit(Op::InitArgs);
                            for a in args {
                                match a {
                                    Arg::Normal(e) => {
                                        self.compile_expr(e)?;
                                        self.emit(Op::Arg);
                                    }
                                    Arg::Spread(e) => {
                                        self.compile_expr(e)?;
                                        self.emit(Op::ArgSpread);
                                    }
                                }
                            }
                            self.emit(if *optional {
                                Op::CallArgsOpt
                            } else {
                                Op::CallArgs
                            });
                        } else {
                            for a in args {
                                if let Arg::Normal(e) = a {
                                    self.compile_expr(e)?;
                                }
                            }
                            self.emit(if *optional {
                                Op::CallOpt(args.len() as u32)
                            } else {
                                Op::Call(args.len() as u32)
                            });
                        }
                    }
                }
            }
            Expr::OptChain { base, links } => {
                self.compile_expr(base)?;
                let mut ever_opt = false;
                let mut prev_was_member = false;
                for link in links {
                    match link {
                        ChainLink::Member { prop, optional } => {
                            ever_opt = ever_opt || *optional;
                            match prop {
                                MemberProp::Ident(name) => {
                                    if ever_opt {
                                        let __ni = self.name_idx(name);
        self.emit(Op::Dup);
        self.emit(Op::GetPropOpt(__ni));
                                    } else {
                                        let __ni = self.name_idx(name);
        self.emit(Op::GetProp(__ni));
                                    }
                                }
                                MemberProp::Computed(ke) => {
                                    self.compile_expr(ke)?;
                                    self.emit(Op::Dup2);
                                    if ever_opt {
                                        self.emit(Op::GetElemOpt);
                                    } else {
                                        self.emit(Op::GetElem);
                                    }
                                }
                                MemberProp::Private(name) => {
                                    let __ni = self.name_idx(&format!("#{}", name));
            self.emit(Op::GetProp(__ni));
                                }
                            }
                            prev_was_member = true;
                        }
                        ChainLink::Call { args, optional } => {
                            ever_opt = ever_opt || *optional;
                            let has_spread = args.iter().any(|a| matches!(a, Arg::Spread(_)));
                            if has_spread {
                                self.emit(Op::InitArgs);
                                for a in args {
                                    match a {
                                        Arg::Normal(e) => {
                                            self.compile_expr(e)?;
                                            self.emit(Op::Arg);
                                        }
                                        Arg::Spread(e) => {
                                            self.compile_expr(e)?;
                                            self.emit(Op::ArgSpread);
                                        }
                                    }
                                }
                                if prev_was_member {
                                    self.emit(if ever_opt {
                                        Op::CallMethodArgsOpt
                                    } else {
                                        Op::CallMethodArgs
                                    });
                                } else {
                                    self.emit(if ever_opt {
                                        Op::CallArgsOpt
                                    } else {
                                        Op::CallArgs
                                    });
                                }
                            } else {
                                for a in args {
                                    if let Arg::Normal(e) = a {
                                        self.compile_expr(e)?;
                                    }
                                }
                                if prev_was_member {
                                    self.emit(if ever_opt {
                                        Op::CallMethodOpt(args.len() as u32)
                                    } else {
                                        Op::CallMethod(args.len() as u32)
                                    });
                                } else {
                                    self.emit(if ever_opt {
                                        Op::CallOpt(args.len() as u32)
                                    } else {
                                        Op::Call(args.len() as u32)
                                    });
                                }
                            }
                            prev_was_member = false;
                        }
                    }
                }
                if prev_was_member {
                    // chain ended with a member access: [base, value] → [value]
                    self.emit(Op::Swap);
                    self.emit(Op::Pop);
                }
            }
            Expr::Assign(op, lhs, rhs) => self.compile_assign(*op, lhs, rhs)?,
            Expr::Update { op, target, prefix } => {
                let inc = matches!(op, UpdateOp::Inc);
                let postfix = !*prefix;
                match &**target {
                    Expr::Ident(name) => {
        if let Some(slot) = self.resolve_slot(name) {
            self.emit(Op::IncDecLocal(slot, inc, postfix));
        } else {
            let __ni = self.name_idx(name);
            self.emit(Op::IncDecVar(__ni, inc, postfix));
        }
                    }
                    Expr::Member { obj, prop, .. } => {
                        self.compile_expr(obj)?;
                        match prop {
                            MemberProp::Ident(name) => {
                                let __ni = self.name_idx(name);
            self.emit(Op::IncDecProp(__ni, inc, postfix));
                            }
                            MemberProp::Computed(ke) => {
                                self.compile_expr(ke)?;
                                self.emit(Op::IncDecElem(inc, postfix));
                            }
                            MemberProp::Private(_) => {
                                return Err(JsError::syntax("cannot update private field"));
                            }
                        }
                    }
                    _ => return Err(JsError::syntax("invalid update target")),
                }
            }
            Expr::Binary(op, a, b) => {
                self.compile_expr(a)?;
                self.compile_expr(b)?;
                self.emit(match op {
                    BinOp::Add => Op::Add,
                    BinOp::Sub => Op::Sub,
                    BinOp::Mul => Op::Mul,
                    BinOp::Div => Op::Div,
                    BinOp::Mod => Op::Mod,
                    BinOp::Pow => Op::Pow,
                    BinOp::Shl => Op::Shl,
                    BinOp::Shr => Op::Shr,
                    BinOp::UShr => Op::UShr,
                    BinOp::BitAnd => Op::BitAnd,
                    BinOp::BitOr => Op::BitOr,
                    BinOp::BitXor => Op::BitXor,
                    BinOp::Lt => Op::Lt,
                    BinOp::Gt => Op::Gt,
                    BinOp::Le => Op::Le,
                    BinOp::Ge => Op::Ge,
                    BinOp::Eq => Op::Eq,
                    BinOp::Ne => Op::Ne,
                    BinOp::StrictEq => Op::StrictEq,
                    BinOp::StrictNe => Op::StrictNe,
                    BinOp::In => Op::In,
                    BinOp::InstanceOf => Op::InstanceOf,
                });
            }
            Expr::Logical(op, a, b) => {
                self.compile_expr(a)?;
                self.emit(Op::Dup);
                let j = match op {
                    LogicalOp::And => self.emit_jump(Op::JumpIfFalse(0)),
                    LogicalOp::Or => self.emit_jump(Op::JumpIfTrue(0)),
                    LogicalOp::Nullish => self.emit_jump(Op::JumpIfNotNullish(0)),
                };
                self.emit(Op::Pop);
                self.compile_expr(b)?;
                let end = self.here();
                self.patch_jump(j, end);
            }
            Expr::Unary(op, target) => {
                match op {
                    UnaryOp::Typeof => {
                        if let Expr::Ident(name) = &**target {
                            // 局部变量（参数/未被闭包捕获的 var）存在 slot 里，
                            // 不在 env vars 中；TypeofVar 只查 env，会误报 undefined。
                            // 优先走 GetLocal(slot) + Typeof，与 Ident 读取路径一致。
                            if let Some(slot) = self.resolve_slot(name) {
                                self.emit(Op::GetLocal(slot));
                                self.emit(Op::Typeof);
                            } else {
                                let __ni = self.name_idx(name);
                                self.emit(Op::TypeofVar(__ni));
                            }
                        } else {
                            self.compile_expr(target)?;
                            self.emit(Op::Typeof);
                        }
                    }
                    UnaryOp::Delete => match &**target {
                        Expr::Ident(name) => {
                            let __ni = self.name_idx(name);
        self.emit(Op::DeleteVar(__ni));
                        }
                        Expr::Member { obj, prop, .. } => {
                            self.compile_expr(obj)?;
                            match prop {
                                MemberProp::Ident(name) => {
                                    let __ni = self.name_idx(name);
        self.emit(Op::DeleteProp(__ni));
                                }
                                MemberProp::Computed(ke) => {
                                    self.compile_expr(ke)?;
                                    self.emit(Op::DeleteElem);
                                }
                                MemberProp::Private(_) => {
                                    self.emit(Op::PushTrue);
                                }
                            }
                        }
                        _ => {
                            self.compile_expr(target)?;
                            self.emit(Op::Pop);
                            self.emit(Op::PushTrue);
                        }
                    },
                    _ => {
                        self.compile_expr(target)?;
                        self.emit(match op {
                            UnaryOp::Neg => Op::Neg,
                            UnaryOp::Plus => Op::Plus,
                            UnaryOp::Not => Op::Not,
                            UnaryOp::BitNot => Op::BitNot,
                            UnaryOp::Void => Op::Void,
                            _ => unreachable!(),
                        });
                    }
                }
            }
            Expr::Conditional(t, c, a) => {
                self.compile_expr(t)?;
                let j = self.emit_jump(Op::JumpIfFalse(0));
                self.compile_expr(c)?;
                let j2 = self.emit_jump(Op::Jump(0));
                let alt_at = self.here();
                self.patch_jump(j, alt_at);
                self.compile_expr(a)?;
                let end = self.here();
                self.patch_jump(j2, end);
            }
            Expr::Sequence(items) => {
                let n = items.len();
                for (i, item) in items.iter().enumerate() {
                    self.compile_expr(item)?;
                    if i + 1 < n {
                        self.emit(Op::Pop);
                    }
                }
            }
            Expr::Yield { star, arg } => {
                if !self.is_generator {
                    return Err(JsError::syntax("yield outside generator"));
                }
                match arg {
                    Some(a) => self.compile_expr(a)?,
                    None => self.emit(Op::PushUndefined),
                }
                if *star {
                    self.emit(Op::GetIter);
                    let l = self.here();
                    let done = self.emit_jump(Op::IterNext(0));
                    self.emit(Op::Yield);
                    self.emit(Op::Pop); // discard sent value
                    self.emit(Op::Jump(l));
                    let done_at = self.here();
                    self.patch_jump(done, done_at);
                    self.emit(Op::IterEnd);
                    // done value remains as the yield* result
                } else {
                    self.emit(Op::Yield);
                }
            }
            Expr::Await(inner) => {
                if !self.is_async {
                    return Err(JsError::syntax("await outside async context"));
                }
                self.compile_expr(inner)?;
                self.emit(Op::Await);
            }
            Expr::Spread(_) => return Err(JsError::syntax("spread outside context")),
            Expr::Member { obj, prop, .. } => {
                self.compile_expr(obj)?;
                match prop {
                    MemberProp::Ident(name) => {
                        let __ni = self.name_idx(name);
            self.emit(Op::GetProp(__ni));
                    }
                    MemberProp::Computed(ke) => {
                        self.compile_expr(ke)?;
                        self.emit(Op::GetElem);
                    }
                    MemberProp::Private(name) => {
                        let __ni = self.name_idx(&format!("#{}", name));
            self.emit(Op::GetProp(__ni));
                    }
                }
            }
        }
        Ok(())
    }

    fn static_key_name(&self, k: &PropKeyInfo) -> Result<String, JsError> {
        Ok(match k {
            PropKeyInfo::Str(s) => s.clone(),
            PropKeyInfo::StrLit(s) => s.to_string_lossy(),
            PropKeyInfo::Num(n) => crate::builtins::number::number_to_string(*n),
            PropKeyInfo::Computed(_) => return Err(JsError::syntax("computed key in static path")),
            PropKeyInfo::None => String::new(),
        })
    }

    fn compile_assign(&mut self, op: AssignOp, lhs: &Expr, rhs: &Expr) -> Result<(), JsError> {
        match lhs {
            Expr::Ident(name) => {
                if name == "__super__" {
                    return Err(JsError::syntax("cannot assign to super"));
                }
                match op {
                    AssignOp::Eq => {
                        // assignment expression yields the assigned value
                        self.compile_expr(rhs)?;
        if let Some(slot) = self.resolve_slot(name) {
            self.emit(Op::Dup);
            self.emit(Op::PutLocal(slot));
        } else {
            let __ni = self.name_idx(name);
            self.emit(Op::Dup);
            self.emit(Op::PutVar(__ni));
        }
                    }
                    AssignOp::LogicalAnd | AssignOp::LogicalOr | AssignOp::Nullish => {
        if let Some(slot) = self.resolve_slot(name) {
            self.emit(Op::GetLocal(slot));
        } else {
            let __ni = self.name_idx(name);
            self.emit(Op::GetVar(__ni));
        }
                        self.emit(Op::Dup);
                        let j = match op {
                            AssignOp::LogicalAnd => self.emit_jump(Op::JumpIfFalse(0)),
                            AssignOp::LogicalOr => self.emit_jump(Op::JumpIfTrue(0)),
                            AssignOp::Nullish => self.emit_jump(Op::JumpIfNotNullish(0)),
                            _ => unreachable!(),
                        };
                        self.emit(Op::Pop);
                        self.compile_expr(rhs)?;
                        self.emit(Op::Dup);
        if let Some(slot) = self.resolve_slot(name) {
            self.emit(Op::PutLocal(slot));
        } else {
            let __ni = self.name_idx(name);
            self.emit(Op::PutVar(__ni));
        }
                        let end = self.here();
                        self.patch_jump(j, end);
                    }
                    bin => {
        if let Some(slot) = self.resolve_slot(name) {
            self.emit(Op::GetLocal(slot));
        } else {
            let __ni = self.name_idx(name);
            self.emit(Op::GetVar(__ni));
        }
                        self.compile_expr(rhs)?;
                        self.emit(bin_op(bin));
                        self.emit(Op::Dup);
        if let Some(slot) = self.resolve_slot(name) {
            self.emit(Op::PutLocal(slot));
        } else {
            let __ni = self.name_idx(name);
            self.emit(Op::PutVar(__ni));
        }
                    }
                }
            }
            Expr::Member { obj, prop, .. } => {
                match prop {
                    MemberProp::Ident(name) => {
                        let ni = self.name_idx(name);
                        match op {
                            AssignOp::Eq => {
                                self.compile_expr(obj)?;
                                self.compile_expr(rhs)?;
                                self.emit(Op::PutPropRet(ni));
                            }
                            AssignOp::LogicalAnd | AssignOp::LogicalOr | AssignOp::Nullish => {
                                self.compile_expr(obj)?;
                                self.emit(Op::Dup);
                                self.emit(Op::GetProp(ni));
                                self.emit(Op::Dup);
                                let j = match op {
                                    AssignOp::LogicalAnd => self.emit_jump(Op::JumpIfFalse(0)),
                                    AssignOp::LogicalOr => self.emit_jump(Op::JumpIfTrue(0)),
                                    AssignOp::Nullish => self.emit_jump(Op::JumpIfNotNullish(0)),
                                    _ => unreachable!(),
                                };
                                self.emit(Op::Pop);
                                self.compile_expr(rhs)?;
                                self.emit(Op::PutPropRet(ni));
                                let j2 = self.emit_jump(Op::Jump(0));
                                let falsey = self.here();
                                self.patch_jump(j, falsey);
                                // [obj, cur] → [cur]
                                self.emit(Op::Swap);
                                self.emit(Op::Pop);
                                let end = self.here();
                                self.patch_jump(j2, end);
                            }
                            bin => {
                                self.compile_expr(obj)?;
                                self.emit(Op::Dup);
                                self.emit(Op::GetProp(ni));
                                self.compile_expr(rhs)?;
                                self.emit(bin_op(bin));
                                self.emit(Op::PutPropRet(ni));
                            }
                        }
                    }
                    MemberProp::Computed(ke) => {
                        match op {
                            AssignOp::Eq => {
                                self.compile_expr(obj)?;
                                self.compile_expr(ke)?;
                                self.compile_expr(rhs)?;
                                self.emit(Op::PutElemRet);
                            }
                            AssignOp::LogicalAnd | AssignOp::LogicalOr | AssignOp::Nullish => {
                                self.compile_expr(obj)?;
                                self.compile_expr(ke)?;
                                self.emit(Op::Dup2);
                                self.emit(Op::GetElem);
                                self.emit(Op::Dup);
                                let j = match op {
                                    AssignOp::LogicalAnd => self.emit_jump(Op::JumpIfFalse(0)),
                                    AssignOp::LogicalOr => self.emit_jump(Op::JumpIfTrue(0)),
                                    AssignOp::Nullish => self.emit_jump(Op::JumpIfNotNullish(0)),
                                    _ => unreachable!(),
                                };
                                self.emit(Op::Pop);
                                self.compile_expr(rhs)?;
                                self.emit(Op::PutElemRet);
                                let j2 = self.emit_jump(Op::Jump(0));
                                let falsey = self.here();
                                self.patch_jump(j, falsey);
                                // [obj, key, cur] → [cur]
                                self.emit(Op::Swap);
                                self.emit(Op::Pop);
                                self.emit(Op::Swap);
                                self.emit(Op::Pop);
                                let end = self.here();
                                self.patch_jump(j2, end);
                            }
                            bin => {
                                self.compile_expr(obj)?;
                                self.compile_expr(ke)?;
                                self.emit(Op::Dup2);
                                self.emit(Op::GetElem);
                                self.compile_expr(rhs)?;
                                self.emit(bin_op(bin));
                                self.emit(Op::PutElemRet);
                            }
                        }
                    }
                    MemberProp::Private(_) => {
                        return Err(JsError::syntax("cannot assign to private field here"));
                    }
                }
            }
            _ => return Err(JsError::syntax("invalid assignment target")),
        }
        Ok(())
    }

    // -- classes -------------------------------------------------------------

    fn compile_class(&mut self, decl: &ClassDecl) -> u32 {
        let mut ctor: Option<Rc<FuncTemplate>> = None;
        let mut proto_methods = Vec::new();
        let mut static_methods = Vec::new();
        let mut fields = Vec::new();
        let mut static_fields = Vec::new();

        for el in &decl.elements {
            match el.kind {
                ClassMemberKind::Field => {
                    let key = self.compile_meth_key(&el.key);
                    let init = {
                        let mut c = FnCompiler::new(String::new(), false, false, true, false);
                        match &el.field_init {
                            Some(e) => {
                                let _ = c.compile_expr(e);
                            }
                            None => {
                                c.emit(Op::PushUndefined);
                            }
                        }
                        c.emit(Op::Return);
                        Rc::new(c.finish())
                    };
                    let f = ClassField { key, init };
                    if el.is_static {
                        static_fields.push(f);
                    } else {
                        fields.push(f);
                    }
                }
                _ => {
                    if let Some(f) = &el.function {
                        let is_ctor_method = !el.is_static
                            && matches!(el.key, ClassKey::Ident(ref n) if n == "constructor")
                            && el.kind == ClassMemberKind::Method;
                        if is_ctor_method {
                            ctor = Some(compile_func(f, false, true, decl.extends.is_some()));
                        } else {
                            let key = self.compile_meth_key(&el.key);
                            let m = ClassMeth {
                                key,
                                kind: match el.kind {
                                    ClassMemberKind::Getter => MethKind::Getter,
                                    ClassMemberKind::Setter => MethKind::Setter,
                                    _ => MethKind::Method,
                                },
                                func: compile_func(f, false, false, false),
                            };
                            if el.is_static {
                                static_methods.push(m);
                            } else {
                                proto_methods.push(m);
                            }
                        }
                    }
                }
            }
        }

        let tmpl = Rc::new(ClassTemplate {
            name: decl.name.clone().unwrap_or_default(),
            ctor,
            proto_methods,
            static_methods,
            fields,
            static_fields,
            has_extends: decl.extends.is_some(),
        });
        if let Some(c) = &tmpl.ctor {
            *c.class_info.borrow_mut() = Some(tmpl.clone());
        }
        let idx = self.consts.len() as u32;
        self.consts.push(Const::Class(tmpl));
        idx
    }

    fn compile_meth_key(&mut self, key: &ClassKey) -> MethKey {
        match key {
            ClassKey::Ident(s) => MethKey::Str(s.clone()),
            ClassKey::Private(s) => MethKey::Str(format!("#{}", s)),
            ClassKey::Expr(e) => {
                let mut c = FnCompiler::new(String::new(), false, false, true, false);
                let _ = c.compile_expr(e);
                c.emit(Op::Return);
                MethKey::KeyFunc(Rc::new(c.finish()))
            }
        }
    }
}

fn bin_op(op: AssignOp) -> Op {
    match op {
        AssignOp::Add => Op::Add,
        AssignOp::Sub => Op::Sub,
        AssignOp::Mul => Op::Mul,
        AssignOp::Div => Op::Div,
        AssignOp::Mod => Op::Mod,
        AssignOp::Pow => Op::Pow,
        AssignOp::Shl => Op::Shl,
        AssignOp::Shr => Op::Shr,
        AssignOp::UShr => Op::UShr,
        AssignOp::BitAnd => Op::BitAnd,
        AssignOp::BitOr => Op::BitOr,
        AssignOp::BitXor => Op::BitXor,
        _ => unreachable!(),
    }
}

/// Public wrappers for the module linker.
pub fn collect_var_decls_public<'a>(
    stmts: &'a [Stmt],
    vars: &mut Vec<String>,
    funcs: &mut Vec<&'a FuncDecl>,
) {
    collect_var_decls(stmts, vars, funcs)
}

pub fn collect_let_decls_public(stmts: &[Stmt], out: &mut Vec<String>) {
    collect_let_decls(stmts, out)
}

/// Collect function-scoped var names and function decl names.
fn collect_var_decls<'a>(stmts: &'a [Stmt], vars: &mut Vec<String>, funcs: &mut Vec<&'a FuncDecl>) {
    for s in stmts {
        match s {
            Stmt::Var(VarKind::Var, ds) => {
                for d in ds {
                    collect_pat_idents(&d.pattern, vars);
                }
            }
            Stmt::Function(f) => {
                if !funcs.iter().any(|g| g.name == f.name) {
                    funcs.push(f);
                }
            }
            Stmt::Block(ss) => collect_var_decls(ss, vars, funcs),
            Stmt::If(_, a, b) => {
                collect_var_decls(std::slice::from_ref(&**a), vars, funcs);
                if let Some(b) = b {
                    collect_var_decls(std::slice::from_ref(&**b), vars, funcs);
                }
            }
            Stmt::While(_, b) | Stmt::DoWhile(b, _) => collect_var_decls(std::slice::from_ref(&**b), vars, funcs),
            Stmt::For { body, .. } => collect_var_decls(std::slice::from_ref(&**body), vars, funcs),
            Stmt::ForInOf { body, .. } => collect_var_decls(std::slice::from_ref(&**body), vars, funcs),
            Stmt::Labeled(_, b) => collect_var_decls(std::slice::from_ref(&**b), vars, funcs),
            Stmt::Try {
                block,
                catch_block,
                finally_block,
                ..
            } => {
                collect_var_decls(block, vars, funcs);
                if let Some(c) = catch_block {
                    collect_var_decls(c, vars, funcs);
                }
                if let Some(f) = finally_block {
                    collect_var_decls(f, vars, funcs);
                }
            }
            Stmt::Switch(_, cases) => {
                for c in cases {
                    collect_var_decls(&c.body, vars, funcs);
                }
            }
            _ => {}
        }
    }
}

/// Collect let/const/class names declared directly at this level.
fn collect_let_decls(stmts: &[Stmt], out: &mut Vec<String>) {
    for s in stmts {
        match s {
            Stmt::Var(VarKind::Let, ds) | Stmt::Var(VarKind::Const, ds) => {
                for d in ds {
                    collect_pat_idents(&d.pattern, out);
                }
            }
            Stmt::Class(c) => {
                if let Some(n) = &c.name {
                    out.push(n.clone());
                }
            }
            _ => {}
        }
    }
}

fn collect_pat_idents(p: &Pattern, out: &mut Vec<String>) {
    match p {
        Pattern::Ident(n) => out.push(n.clone()),
        Pattern::Assign(a, _) => collect_pat_idents(a, out),
        Pattern::Array(elems, rest) => {
            for e in elems.iter().flatten() {
                collect_pat_idents(e, out);
            }
            if let Some(r) = rest {
                collect_pat_idents(r, out);
            }
        }
        Pattern::Object(props, rest) => {
            for p in props {
                collect_pat_idents(&p.value, out);
            }
            if let Some(r) = rest {
                collect_pat_idents(r, out);
            }
        }
        Pattern::Rest(r) => collect_pat_idents(r, out),
    }
}

/// Does this code reference `arguments`? (descends into arrows only)
fn uses_arguments(stmts: &[Stmt]) -> bool {
    stmts.iter().any(uses_arguments_stmt)
}

fn uses_arguments_stmt(s: &Stmt) -> bool {
    match s {
        Stmt::Expr(e) => uses_arguments_expr(e),
        Stmt::Var(_, ds) => ds
            .iter()
            .any(|d| d.init.as_ref().map(|e| uses_arguments_expr(e)).unwrap_or(false)),
        Stmt::Block(ss) => uses_arguments(ss),
        Stmt::If(t, a, b) => {
            uses_arguments_expr(t)
                || uses_arguments_stmt(a)
                || b.as_ref().map(|b| uses_arguments_stmt(b)).unwrap_or(false)
        }
        Stmt::While(t, b) => uses_arguments_expr(t) || uses_arguments_stmt(b),
        Stmt::DoWhile(b, t) => uses_arguments_stmt(b) || uses_arguments_expr(t),
        Stmt::For { init, test, update, body } => {
            let ih = init
                .as_ref()
                .map(|h| match h {
                    ForHead::Expr(e) => uses_arguments_expr(e),
                    ForHead::Var(_, ds) => ds
                        .iter()
                        .any(|d| d.init.as_ref().map(|e| uses_arguments_expr(e)).unwrap_or(false)),
                    _ => false,
                })
                .unwrap_or(false);
            ih
                || test.as_ref().map(|e| uses_arguments_expr(e)).unwrap_or(false)
                || update.as_ref().map(|e| uses_arguments_expr(e)).unwrap_or(false)
                || uses_arguments_stmt(body)
        }
        Stmt::ForInOf { head, body } => {
            let h = match head {
                ForInOfHead::Decl(_, _, e, _, _) | ForInOfHead::Expr(_, e, _) => uses_arguments_expr(e),
            };
            h || uses_arguments_stmt(body)
        }
        Stmt::Return(Some(e)) => uses_arguments_expr(e),
        Stmt::Throw(e) => uses_arguments_expr(e),
        Stmt::Switch(d, cases) => {
            uses_arguments_expr(d)
                || cases.iter().any(|c| {
                    c.test
                        .as_ref()
                        .map(|t| uses_arguments_expr(t))
                        .unwrap_or(false)
                        || uses_arguments(&c.body)
                })
        }
        Stmt::Try { block, catch_block, finally_block, .. } => {
            uses_arguments(block)
                || catch_block.as_ref().map(|c| uses_arguments(c)).unwrap_or(false)
                || finally_block.as_ref().map(|f| uses_arguments(f)).unwrap_or(false)
        }
        Stmt::Labeled(_, b) => uses_arguments_stmt(b),
        Stmt::Function(_) | Stmt::Class(_) => false,
        _ => false,
    }
}

fn uses_arguments_expr(e: &Expr) -> bool {
    match e {
        Expr::Ident(n) => n == "arguments",
        Expr::Member { obj, prop, .. } => {
            uses_arguments_expr(obj)
                || match prop {
                    MemberProp::Computed(ke) => uses_arguments_expr(ke),
                    _ => false,
                }
        }
        Expr::OptChain { base, links } => {
            uses_arguments_expr(base)
                || links.iter().any(|l| match l {
                    ChainLink::Member { prop, .. } => match prop {
                        MemberProp::Computed(ke) => uses_arguments_expr(ke),
                        _ => false,
                    },
                    ChainLink::Call { args, .. } => args.iter().any(|a| match a {
                        Arg::Normal(e) | Arg::Spread(e) => uses_arguments_expr(e),
                    }),
                })
        }
        Expr::Call { callee, args, .. } => {
            uses_arguments_expr(callee)
                || args.iter().any(|a| match a {
                    Arg::Normal(e) | Arg::Spread(e) => uses_arguments_expr(e),
                })
        }
        Expr::New(callee, args) => {
            uses_arguments_expr(callee)
                || args.iter().any(|a| match a {
                    Arg::Normal(e) | Arg::Spread(e) => uses_arguments_expr(e),
                })
        }
        Expr::Assign(_, a, b) => uses_arguments_expr(a) || uses_arguments_expr(b),
        Expr::Update { target, .. } => uses_arguments_expr(target),
        Expr::Binary(_, a, b) | Expr::Logical(_, a, b) => {
            uses_arguments_expr(a) || uses_arguments_expr(b)
        }
        Expr::Unary(_, a) => uses_arguments_expr(a),
        Expr::Conditional(a, b, c) => {
            uses_arguments_expr(a) || uses_arguments_expr(b) || uses_arguments_expr(c)
        }
        Expr::Sequence(items) => items.iter().any(uses_arguments_expr),
        Expr::Yield { arg, .. } => arg.as_ref().map(|a| uses_arguments_expr(a)).unwrap_or(false),
        Expr::Await(a) => uses_arguments_expr(a),
        Expr::Template(parts) => parts.iter().any(|p| match p {
            TplPart::Expr(e) => uses_arguments_expr(e),
            _ => false,
        }),
        Expr::TaggedTemplate { tag, parts } => {
            uses_arguments_expr(tag)
                || parts.iter().any(|p| match p {
                    TplPart::Expr(e) => uses_arguments_expr(e),
                    _ => false,
                })
        }
        Expr::Array(elems) => elems.iter().flatten().any(uses_arguments_expr),
        Expr::Object(props) => props.iter().any(|p| {
            (match &p.key {
                PropKeyInfo::Computed(e) => uses_arguments_expr(e),
                _ => false,
            }) || uses_arguments_expr(&p.value)
        }),
        Expr::Arrow { body, .. } => match &**body {
            ArrowBody::Expr(e) => uses_arguments_expr(e),
            ArrowBody::Stmts(ss) => uses_arguments(ss),
        },
        Expr::Function(_) => false,
        Expr::Class(c) => c
            .elements
            .iter()
            .any(|el| el.field_init.as_ref().map(|e| uses_arguments_expr(e)).unwrap_or(false)),
        Expr::Spread(e) => uses_arguments_expr(e),
        _ => false,
    }
}

/// Identifiers referenced inside NESTED functions/arrows within `stmts`.
/// Used to decide which function-scoped vars must stay in the environment
/// for closure capture (a var only touched by its own function can live in
/// a frame slot).
fn collect_nested_idents(stmts: &[Stmt], out: &mut HashSet<String>) {
    for s in stmts {
        collect_nested_stmt(s, 0, out);
    }
}

/// depth 0 = current function body; >= 1 = inside a nested function
fn collect_nested_stmt(s: &Stmt, depth: usize, out: &mut HashSet<String>) {
    match s {
        Stmt::Expr(e) => collect_nested_expr(e, depth, out),
        Stmt::Var(_, ds) => {
            for d in ds {
                if depth > 0 {
                    collect_pat_idents_set(&d.pattern, out);
                }
                if let Some(e) = &d.init {
                    collect_nested_expr(e, depth, out);
                }
            }
        }
        Stmt::Block(ss) => collect_nested_stmt_list(ss, depth, out),
        Stmt::If(t, a, b) => {
            collect_nested_expr(t, depth, out);
            collect_nested_stmt(a, depth, out);
            if let Some(b) = b {
                collect_nested_stmt(b, depth, out);
            }
        }
        Stmt::While(t, b) | Stmt::DoWhile(b, t) => {
            collect_nested_expr(t, depth, out);
            collect_nested_stmt(b, depth, out);
        }
        Stmt::For { init, test, update, body } => {
            if let Some(h) = init {
                match h {
                    ForHead::Var(_, ds) | ForHead::LetConst(_, ds) => {
                        for d in ds {
                            if depth > 0 {
                                collect_pat_idents_set(&d.pattern, out);
                            }
                            if let Some(e) = &d.init {
                                collect_nested_expr(e, depth, out);
                            }
                        }
                    }
                    ForHead::Expr(e) => collect_nested_expr(e, depth, out),
                }
            }
            if let Some(t) = test {
                collect_nested_expr(t, depth, out);
            }
            if let Some(u) = update {
                collect_nested_expr(u, depth, out);
            }
            collect_nested_stmt(body, depth, out);
        }
        Stmt::ForInOf { head, body } => {
            match head {
                ForInOfHead::Decl(_, pat, e, _, _) | ForInOfHead::Expr(pat, e, _) => {
                    if depth > 0 {
                        collect_pat_idents_set(pat, out);
                    }
                    collect_nested_expr(e, depth, out);
                }
            }
            collect_nested_stmt(body, depth, out);
        }
        Stmt::Return(Some(e)) | Stmt::Throw(e) => collect_nested_expr(e, depth, out),
        Stmt::Labeled(_, b) => collect_nested_stmt(b, depth, out),
        Stmt::Switch(d, cases) => {
            collect_nested_expr(d, depth, out);
            for c in cases {
                if let Some(t) = &c.test {
                    collect_nested_expr(t, depth, out);
                }
                collect_nested_stmt_list(&c.body, depth, out);
            }
        }
        Stmt::Try { block, catch_param, catch_block, finally_block } => {
            collect_nested_stmt_list(block, depth, out);
            if let Some(p) = catch_param {
                if depth > 0 {
                    collect_pat_idents_set(p, out);
                }
            }
            if let Some(c) = catch_block {
                collect_nested_stmt_list(c, depth, out);
            }
            if let Some(f) = finally_block {
                collect_nested_stmt_list(f, depth, out);
            }
        }
        Stmt::Function(f) => {
            collect_nested_stmt_list(&f.body.stmts, depth + 1, out);
        }
        Stmt::Class(c) => {
            if let Some(e) = &c.extends {
                collect_nested_expr(e, depth, out);
            }
            for el in &c.elements {
                if let Some(e) = &el.field_init {
                    collect_nested_expr(e, depth + 1, out);
                }
                if let Some(f) = &el.function {
                    collect_nested_stmt_list(&f.body.stmts, depth + 1, out);
                }
                if let ClassKey::Expr(e) = &el.key {
                    collect_nested_expr(e, depth, out);
                }
            }
        }
        _ => {}
    }
}

fn collect_nested_stmt_list(ss: &[Stmt], depth: usize, out: &mut HashSet<String>) {
    for s in ss {
        collect_nested_stmt(s, depth, out);
    }
}

fn collect_nested_expr(e: &Expr, depth: usize, out: &mut HashSet<String>) {
    match e {
        Expr::Ident(n) => {
            if depth > 0 {
                out.insert(n.clone());
            }
        }
        Expr::Member { obj, prop, .. } => {
            collect_nested_expr(obj, depth, out);
            if let MemberProp::Computed(ke) = prop {
                collect_nested_expr(ke, depth, out);
            }
        }
        Expr::OptChain { base, links } => {
            collect_nested_expr(base, depth, out);
            for l in links {
                match l {
                    ChainLink::Member { prop, .. } => {
                        if let MemberProp::Computed(ke) = prop {
                            collect_nested_expr(ke, depth, out);
                        }
                    }
                    ChainLink::Call { args, .. } => {
                        for a in args {
                            if let Arg::Normal(x) | Arg::Spread(x) = a {
                                collect_nested_expr(x, depth, out);
                            }
                        }
                    }
                }
            }
        }
        Expr::Call { callee, args, .. } => {
            collect_nested_expr(callee, depth, out);
            for a in args {
                if let Arg::Normal(x) | Arg::Spread(x) = a {
                    collect_nested_expr(x, depth, out);
                }
            }
        }
        Expr::New(callee, args) => {
            collect_nested_expr(callee, depth, out);
            for a in args {
                if let Arg::Normal(x) | Arg::Spread(x) = a {
                    collect_nested_expr(x, depth, out);
                }
            }
        }
        Expr::Assign(_, a, b) => {
            collect_nested_expr(a, depth, out);
            collect_nested_expr(b, depth, out);
        }
        Expr::Update { target, .. } => collect_nested_expr(target, depth, out),
        Expr::Binary(_, a, b) | Expr::Logical(_, a, b) => {
            collect_nested_expr(a, depth, out);
            collect_nested_expr(b, depth, out);
        }
        Expr::Unary(_, a) => collect_nested_expr(a, depth, out),
        Expr::Conditional(a, b, c) => {
            collect_nested_expr(a, depth, out);
            collect_nested_expr(b, depth, out);
            collect_nested_expr(c, depth, out);
        }
        Expr::Sequence(items) => items.iter().for_each(|x| collect_nested_expr(x, depth, out)),
        Expr::Yield { arg, .. } => {
            if let Some(a) = arg {
                collect_nested_expr(a, depth, out);
            }
        }
        Expr::Await(a) => collect_nested_expr(a, depth, out),
        Expr::Template(parts) => {
            for p in parts {
                if let TplPart::Expr(x) = p {
                    collect_nested_expr(x, depth, out);
                }
            }
        }
        Expr::TaggedTemplate { tag, parts } => {
            collect_nested_expr(tag, depth, out);
            for p in parts {
                if let TplPart::Expr(x) = p {
                    collect_nested_expr(x, depth, out);
                }
            }
        }
        Expr::Array(elems) => elems.iter().flatten().for_each(|x| collect_nested_expr(x, depth, out)),
        Expr::Object(props) => {
            for p in props {
                if let PropKeyInfo::Computed(k) = &p.key {
                    collect_nested_expr(k, depth, out);
                }
                collect_nested_expr(&p.value, depth, out);
            }
        }
        Expr::Arrow { params, body, .. } => {
            for p in params {
                if depth > 0 {
                    collect_pat_idents_set(p, out);
                }
            }
            match &**body {
                ArrowBody::Expr(x) => collect_nested_expr(x, depth + 1, out),
                ArrowBody::Stmts(ss) => collect_nested_stmt_list(ss, depth + 1, out),
            }
        }
        Expr::Function(f) => collect_nested_stmt_list(&f.body.stmts, depth + 1, out),
        Expr::Class(c) => {
            for el in &c.elements {
                if let Some(e) = &el.field_init {
                    collect_nested_expr(e, depth + 1, out);
                }
                if let Some(f) = &el.function {
                    collect_nested_stmt_list(&f.body.stmts, depth + 1, out);
                }
            }
        }
        Expr::Spread(x) => collect_nested_expr(x, depth, out),
        _ => {}
    }
}



/// All identifiers referenced anywhere in `stmts`, including inside nested
/// functions/arrows (used to decide which function-scoped vars must stay in
/// the environment for closure capture).
fn collect_captured(stmts: &[Stmt], out: &mut HashSet<String>) {
    for s in stmts {
        collect_captured_stmt(s, out);
    }
}

fn collect_captured_stmt(s: &Stmt, out: &mut HashSet<String>) {
    match s {
        Stmt::Expr(e) => collect_captured_expr(e, out),
        Stmt::Var(_, ds) => {
            for d in ds {
                collect_pat_idents_set(&d.pattern, out);
                if let Some(e) = &d.init {
                    collect_captured_expr(e, out);
                }
            }
        }
        Stmt::Block(ss) => collect_captured(ss, out),
        Stmt::If(t, a, b) => {
            collect_captured_expr(t, out);
            collect_captured_stmt(a, out);
            if let Some(b) = b {
                collect_captured_stmt(b, out);
            }
        }
        Stmt::While(t, b) | Stmt::DoWhile(b, t) => {
            collect_captured_expr(t, out);
            collect_captured_stmt(b, out);
        }
        Stmt::For { init, test, update, body } => {
            if let Some(h) = init {
                match h {
                    ForHead::Var(_, ds) | ForHead::LetConst(_, ds) => {
                        for d in ds {
                            collect_pat_idents_set(&d.pattern, out);
                            if let Some(e) = &d.init {
                                collect_captured_expr(e, out);
                            }
                        }
                    }
                    ForHead::Expr(e) => collect_captured_expr(e, out),
                }
            }
            if let Some(t) = test {
                collect_captured_expr(t, out);
            }
            if let Some(u) = update {
                collect_captured_expr(u, out);
            }
            collect_captured_stmt(body, out);
        }
        Stmt::ForInOf { head, body } => {
            match head {
                ForInOfHead::Decl(_, pat, e, _, _) | ForInOfHead::Expr(pat, e, _) => {
                    collect_pat_idents_set(pat, out);
                    collect_captured_expr(e, out);
                }
            }
            collect_captured_stmt(body, out);
        }
        Stmt::Return(Some(e)) | Stmt::Throw(e) => collect_captured_expr(e, out),
        Stmt::Labeled(_, b) => collect_captured_stmt(b, out),
        Stmt::Switch(d, cases) => {
            collect_captured_expr(d, out);
            for c in cases {
                if let Some(t) = &c.test {
                    collect_captured_expr(t, out);
                }
                collect_captured(&c.body, out);
            }
        }
        Stmt::Try { block, catch_param, catch_block, finally_block } => {
            collect_captured(block, out);
            if let Some(p) = catch_param {
                collect_pat_idents_set(p, out);
            }
            if let Some(c) = catch_block {
                collect_captured(c, out);
            }
            if let Some(f) = finally_block {
                collect_captured(f, out);
            }
        }
        Stmt::Function(f) => {
            out.insert(f.name.clone());
            collect_captured(&f.body.stmts, out);
        }
        Stmt::Class(c) => {
            if let Some(n) = &c.name {
                out.insert(n.clone());
            }
            for el in &c.elements {
                if let Some(e) = &el.field_init {
                    collect_captured_expr(e, out);
                }
                if let Some(f) = &el.function {
                    collect_captured(&f.body.stmts, out);
                }
                if let ClassKey::Expr(e) = &el.key {
                    collect_captured_expr(e, out);
                }
            }
        }
        _ => {}
    }
}

fn collect_captured_expr(e: &Expr, out: &mut HashSet<String>) {
    match e {
        Expr::Ident(n) => {
            out.insert(n.clone());
        }
        Expr::Member { obj, prop, .. } => {
            collect_captured_expr(obj, out);
            if let MemberProp::Computed(ke) = prop {
                collect_captured_expr(ke, out);
            }
        }
        Expr::OptChain { base, links } => {
            collect_captured_expr(base, out);
            for l in links {
                match l {
                    ChainLink::Member { prop, .. } => {
                        if let MemberProp::Computed(ke) = prop {
                            collect_captured_expr(ke, out);
                        }
                    }
                    ChainLink::Call { args, .. } => {
                        for a in args {
                            if let Arg::Normal(x) | Arg::Spread(x) = a {
                                collect_captured_expr(x, out);
                            }
                        }
                    }
                }
            }
        }
        Expr::Call { callee, args, .. } => {
            collect_captured_expr(callee, out);
            for a in args {
                if let Arg::Normal(x) | Arg::Spread(x) = a {
                    collect_captured_expr(x, out);
                }
            }
        }
        Expr::New(callee, args) => {
            collect_captured_expr(callee, out);
            for a in args {
                if let Arg::Normal(x) | Arg::Spread(x) = a {
                    collect_captured_expr(x, out);
                }
            }
        }
        Expr::Assign(_, a, b) => {
            collect_captured_expr(a, out);
            collect_captured_expr(b, out);
        }
        Expr::Update { target, .. } => collect_captured_expr(target, out),
        Expr::Binary(_, a, b) | Expr::Logical(_, a, b) => {
            collect_captured_expr(a, out);
            collect_captured_expr(b, out);
        }
        Expr::Unary(_, a) => collect_captured_expr(a, out),
        Expr::Conditional(a, b, c) => {
            collect_captured_expr(a, out);
            collect_captured_expr(b, out);
            collect_captured_expr(c, out);
        }
        Expr::Sequence(items) => items.iter().for_each(|x| collect_captured_expr(x, out)),
        Expr::Yield { arg, .. } => {
            if let Some(a) = arg {
                collect_captured_expr(a, out);
            }
        }
        Expr::Await(a) => collect_captured_expr(a, out),
        Expr::Template(parts) => {
            for p in parts {
                if let TplPart::Expr(x) = p {
                    collect_captured_expr(x, out);
                }
            }
        }
        Expr::TaggedTemplate { tag, parts } => {
            collect_captured_expr(tag, out);
            for p in parts {
                if let TplPart::Expr(x) = p {
                    collect_captured_expr(x, out);
                }
            }
        }
        Expr::Array(elems) => elems.iter().flatten().for_each(|x| collect_captured_expr(x, out)),
        Expr::Object(props) => {
            for p in props {
                if let PropKeyInfo::Computed(k) = &p.key {
                    collect_captured_expr(k, out);
                }
                collect_captured_expr(&p.value, out);
            }
        }
        Expr::Arrow { params, body, .. } => {
            for p in params {
                collect_pat_idents_set(p, out);
            }
            match &**body {
                ArrowBody::Expr(x) => collect_captured_expr(x, out),
                ArrowBody::Stmts(ss) => collect_captured(ss, out),
            }
        }
        Expr::Function(f) => collect_captured(&f.body.stmts, out),
        Expr::Class(c) => {
            for el in &c.elements {
                if let Some(e) = &el.field_init {
                    collect_captured_expr(e, out);
                }
                if let Some(f) = &el.function {
                    collect_captured(&f.body.stmts, out);
                }
            }
        }
        Expr::Spread(x) => collect_captured_expr(x, out),
        _ => {}
    }
}

fn collect_pat_idents_set(p: &Pattern, out: &mut HashSet<String>) {
    let mut tmp = Vec::new();
    collect_pat_idents(p, &mut tmp);
    for n in tmp {
        out.insert(n);
    }
}
