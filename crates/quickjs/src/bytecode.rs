//! Bytecode: opcodes and function templates (mirrors quickjs's
//! JSFunctionBytecode / OPxxx definitions).

use crate::ast::Pattern;
use crate::value::{PropKey, Value};
use std::cell::RefCell;
use std::rc::Rc;

/// Compiled function template (like JSFunctionBytecode).
pub struct FuncTemplate {
    pub name: String,
    pub params: Vec<Pattern>,
    pub code: Vec<Op>,
    pub consts: Vec<Const>,
    pub names: Vec<String>,
    /// keys[i] = PropKey::Str(names[i]) — precomputed so property access
    /// ops don't allocate a fresh string per access
    pub keys: Vec<PropKey>,
    /// function-local variable slot count (vars/params not captured by
    /// closures live in Frame::locals, skipping env-chain lookups)
    pub n_slots: u32,
    pub is_async: bool,
    pub is_generator: bool,
    pub is_arrow: bool,
    /// named function expression: bind own name inside a wrapper scope
    pub self_named_expr: bool,
    /// class constructor
    pub is_class_ctor: bool,
    /// owning class (for constructors); set after the ClassTemplate is built
    pub class_info: RefCell<Option<Rc<ClassTemplate>>>,
}

impl FuncTemplate {
    pub fn new(name: String) -> FuncTemplate {
        FuncTemplate {
            name,
            params: Vec::new(),
            code: Vec::new(),
            consts: Vec::new(),
            names: Vec::new(),
            keys: Vec::new(),
            n_slots: 0,
            is_async: false,
            is_generator: false,
            is_arrow: false,
            self_named_expr: false,
            is_class_ctor: false,
            class_info: RefCell::new(None),
        }
    }
}

/// Constant pool entry.
pub enum Const {
    Val(Value),
    Func(Rc<FuncTemplate>),
    Class(Rc<ClassTemplate>),
    Regex(String, String),
}

/// A class definition compiled for `MakeClass`.
pub struct ClassTemplate {
    pub name: String,
    pub ctor: Option<Rc<FuncTemplate>>,
    pub proto_methods: Vec<ClassMeth>,
    pub static_methods: Vec<ClassMeth>,
    /// instance field initializers, evaluated in order after super()
    pub fields: Vec<ClassField>,
    /// static field initializers, evaluated at class creation
    pub static_fields: Vec<ClassField>,
    pub has_extends: bool,
}

pub struct ClassMeth {
    pub key: MethKey,
    pub kind: MethKind,
    pub func: Rc<FuncTemplate>,
}

#[derive(Clone)]
pub enum MethKey {
    Str(String),
    Computed,
    /// index into the class template's field key programs: the key
    /// expression is compiled as a mini function evaluated at class creation
    KeyFunc(Rc<FuncTemplate>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MethKind {
    Method,
    Getter,
    Setter,
}

pub struct ClassField {
    pub key: MethKey,
    /// initializer function: evaluates init expr, returns value
    pub init: Rc<FuncTemplate>,
}

/// One bytecode operation. Immediates are inline operands.
#[derive(Clone, Debug)]
pub enum Op {
    // constants & stack
    PushUndefined,
    PushNull,
    PushTrue,
    PushFalse,
    PushConst(u32),
    PushThis,
    PushNewTarget,
    Dup,
    Dup2,
    Dup3,
    Swap,
    Pop,

    // variables
    GetVar(u32),
    PutVar(u32),
    /// read/write a function-local variable slot (no env-chain walk)
    GetLocal(u32),
    PutLocal(u32),
    IncDecLocal(u32, bool, bool),
    /// set binding in the env one level up (for `for(let)` copy semantics)
    PutVarOuter(u32),
    /// declare var binding in current env, value = undefined
    DefVar(u32),
    /// declare let/const binding, uninitialized (TDZ)
    DefLet(u32),
    /// pop value and initialize the declared binding
    InitBinding(u32),
    /// create closure from const pool Func template, capturing current env
    Closure(u32),
    /// named function expression: closure wrapped in scope with own name
    ClosureNamed(u32),
    /// push the `arguments` object of the current function frame
    Arguments,
    /// declare function-scoped var binding on the global object (sloppy top level)
    DefVarGlobal(u32),

    // params
    GetArg(u32),
    /// array of args from index on
    GetRestArgs(u32),

    // scope environments
    PushScope,
    PopScope,
    /// push catch scope: bind name to the pending exception value
    CatchBind(u32),

    // property access
    GetProp(u32),
    /// like GetProp but yields undefined for null/undefined base (?.)
    GetPropOpt(u32),
    /// pop value, pop obj, set, push value back (assignment result)
    PutPropRet(u32),
    GetElem,
    GetElemOpt,
    PutElemRet,
    /// delete property; pops obj, pushes bool
    DeleteProp(u32),
    DeleteElem,
    /// delete variable binding; pushes bool
    DeleteVar(u32),

    // super property access
    GetSuperProp(u32),
    PutSuperProp(u32),
    /// super(...) call in derived constructor
    SuperCall(u32),
    /// super(...) with args from the spread accumulator
    SuperCallArgs,

    // inc/dec
    IncDecVar(u32, bool /*inc*/, bool /*postfix*/),
    IncDecProp(u32, bool, bool),
    IncDecElem(bool, bool),

    // arithmetic / logic (pop 2 push 1 or pop 1 push 1)
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Neg,
    Plus,
    Not,
    BitNot,
    Shl,
    Shr,
    UShr,
    BitAnd,
    BitOr,
    BitXor,
    Lt,
    Gt,
    Le,
    Ge,
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    In,
    InstanceOf,
    Typeof,
    /// typeof on a variable: never throws, undefined if unbound
    TypeofVar(u32),
    Void,

    // jumps & control (targets are absolute code indices)
    Jump(usize),
    /// pop; jump if falsy
    JumpIfFalse(usize),
    /// pop; jump if truthy
    JumpIfTrue(usize),
    /// pop; jump if NOT null/undefined (keeps remaining copy for ??)
    JumpIfNotNullish(usize),
    /// pop; jump if not strictly undefined (keeps remaining copy for defaults)
    JumpIfNotUndefined(usize),
    /// iterator next: stack [iter]; if done push result.value and jump to
    /// target (stack [iter, doneval]); else push value (stack [iter, v])
    IterNext(usize),
    /// pop iterator and close it (call return() if present)
    IterEnd,
    /// pop iterator, collect remaining values into a new array (rest element)
    IterRest,
    /// pop obj, push array of own+inherited enumerable string keys (for-in)
    ForInKeys,
    /// pop iterable, push iterator (stack [iter])
    GetIter,
    /// pop obj, push async iterator
    GetAsyncIter,
    /// await: pops promise, suspends frame until settled
    Await,
    /// suspend generator with top of stack as yielded value
    Yield,
    /// yield*: delegate to iterator: stack [iter]; each next value yielded;
    /// done value becomes result (used by compiler expansion instead)

    // calls
    Call(u32),
    /// stack: [this, func, args...] — method call
    CallMethod(u32),
    /// optional call: if func is nullish push undefined, don't call
    CallOpt(u32),
    CallMethodOpt(u32),
    New(u32),
    /// spread-call accumulator
    InitArgs,
    /// pop value, append to args accumulator
    Arg,
    /// pop iterable, append all elements to args accumulator
    ArgSpread,
    /// stack: [func] + args accumulator → call
    CallArgs,
    /// optional variant of CallArgs
    CallArgsOpt,
    /// stack: [this, func] + args accumulator → method call
    CallMethodArgs,
    /// optional variant of CallMethodArgs
    CallMethodArgsOpt,
    /// stack: [ctor] + args accumulator → construct
    NewArgs,

    // compound assignment glue
    /// pop value, pop obj, set prop, NO push (for chained ops)
    PutProp,
    PutElem,

    // data structures
    NewArray,
    /// pop value, append to array below on stack
    ArrayPush,
    /// pop iterable, append all to array below
    ArrayPushSpread,
    /// append a hole to array below
    ArrayHole,
    /// pop value, set at index on array below (dense w/ holes)
    ArraySetIdx(u32),
    NewObject,
    /// pop value, pop obj, set property
    SetPropByName(u32),
    /// pop value, pop key, pop obj, set property
    SetPropComputed,
    /// pop getter fn, pop obj, define accessor
    SetPropGetter(u32),
    SetPropSetter(u32),
    /// pop src object, copy own enumerable props onto object below
    ObjSpread,
    /// pop src object, create object of remaining own enumerable props
    /// excluding the given keys
    ObjRest(Vec<String>),

    // classes
    /// pop super value (if extends), create class from template const
    MakeClass(u32),
    /// create `this` from new.target prototype (base constructor)
    CreateThis,
    /// run instance field initializers (class ctor prologue helper)
    InitInstanceFields,

    // regex & misc
    RegExp(u32, u32), // const idx of source string, const idx of flags string

    // functions & return
    Return,
    /// return undefined (implicit)
    ReturnUndef,

    // exceptions
    /// push try entry: on throw jump to catch target (restores stack,
    /// pushes the exception value)
    TryStart(usize),
    TryEnd,
    /// pop value and throw it
    Throw,
    /// throw ReferenceError: not defined
    ThrowNotDefined(u32),
    /// throw TypeError: not a function / not constructable
    ThrowNotCallable,
    ThrowNotConstructor,

    // no-ops
    Nop,
    /// template literal join: pops `count` parts, pushes string
    TemplateJoin(u32),
}
