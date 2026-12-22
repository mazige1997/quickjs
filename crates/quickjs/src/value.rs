//! Core JavaScript value model.
//!
//! Mirrors QuickJS's JSValueUnion + JSSharedObject design, expressed with
//! Rust types: a tagged enum for values and `Rc<RefCell<..>>` shared objects.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

// ---------------------------------------------------------------------------
// JsString — UTF-16 code units, like ECMAScript string values.
// ---------------------------------------------------------------------------

/// FxHasher — a fast, dependency-free non-cryptographic hasher. Default
/// SipHash resists DoS but is ~5x slower; engine hash maps are keyed by
/// engine-controlled strings so collision resistance is unnecessary.
#[derive(Default)]
pub struct FxHasher {
    hash: u64,
}

const FX_SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

impl FxHasher {
    #[inline]
    fn add_to_hash(&mut self, i: u64) {
        self.hash = (self.hash.rotate_left(5) ^ i).wrapping_mul(FX_SEED);
    }
}

impl std::hash::Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for c in &mut chunks {
            let v = u64::from_le_bytes(c.try_into().unwrap());
            self.add_to_hash(v);
        }
        let rest = chunks.remainder();
        for (i, b) in rest.iter().enumerate() {
            self.add_to_hash((*b as u64) << (i * 8));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add_to_hash(i as u64);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add_to_hash(i);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}

pub type FxBuildHasher = std::hash::BuildHasherDefault<FxHasher>;
pub type FxHashMap<K, V> = HashMap<K, V, FxBuildHasher>;

pub fn js_string_hash(units: &[u16]) -> u64 {
    use std::hash::Hasher;
    let mut h = FxHasher::default();
    for u in units {
        h.write_u16(*u);
    }
    h.finish()
}

#[derive(Clone)]
pub struct JsString(Rc<JsStringInner>);

#[derive(Debug)]
pub struct JsStringInner {
    units: Vec<u16>,
    /// lazily-computed FxHash of the code units (0 = not yet computed).
    /// Lazy matters: strings built incrementally by `+=` loops would pay
    /// O(n) hashing per concat if computed eagerly, turning O(n²) copies
    /// into O(n²) hashing too.
    hash: std::cell::Cell<u64>,
}

impl JsString {
    pub fn from_utf16(units: Vec<u16>) -> JsString {
        JsString(Rc::new(JsStringInner {
            hash: std::cell::Cell::new(0),
            units,
        }))
    }

    pub fn from_str(s: &str) -> JsString {
        JsString(Rc::new(JsStringInner {
            hash: std::cell::Cell::new(0),
            units: s.encode_utf16().collect(),
        }))
    }

    pub fn units(&self) -> &[u16] {
        &self.0.units
    }

    /// FxHash of the code units, computed on first use and cached.
    /// 0 is used as the "not yet computed" sentinel (a real hash of 0 is
    /// vanishingly rare and merely causes recomputation).
    pub fn hash(&self) -> u64 {
        let cached = self.0.hash.get();
        if cached != 0 {
            return cached;
        }
        let h = js_string_hash(&self.0.units);
        self.0.hash.set(h);
        h
    }

    pub fn len(&self) -> usize {
        self.0.units.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.units.is_empty()
    }

    pub fn char_at(&self, i: usize) -> Option<u16> {
        self.0.units.get(i).copied()
    }

    /// Decode to a Rust String (lossy: lone surrogates become U+FFFD).
    pub fn to_string_lossy(&self) -> String {
        String::from_utf16_lossy(&self.0.units)
    }

    pub fn concat(&self, other: &JsString) -> JsString {
        let mut v = Vec::with_capacity(self.len() + other.len());
        v.extend_from_slice(&self.0.units);
        v.extend_from_slice(&other.0.units);
        JsString::from_utf16(v)
    }

    pub fn slice(&self, start: usize, end: usize) -> JsString {
        let end = end.min(self.len());
        let start = start.min(end);
        JsString::from_utf16(self.0.units[start..end].to_vec())
    }

    /// Numeric index key ("0", "1", ...) or None. Mirrors QuickJS's
    /// js_is_array_index: canonical uint32 form only.
    pub fn array_index(&self) -> Option<u32> {
        let units = &self.0.units;
        if units.is_empty() || units.len() > 10 {
            return None;
        }
        let s = self.to_string_lossy();
        if s == "0" {
            return Some(0);
        }
        if s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse::<u32>().ok().filter(|n| *n != u32::MAX)
    }

    pub fn strict_equals(&self, other: &JsString) -> bool {
        Rc::ptr_eq(&self.0, &other.0) || self.0.units == other.0.units
    }
}

impl fmt::Debug for JsString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.to_string_lossy())
    }
}

impl std::hash::Hash for JsString {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u64(self.hash());
    }
}

impl PartialEq for JsString {
    fn eq(&self, other: &Self) -> bool {
        self.strict_equals(other)
    }
}

impl Eq for JsString {}

impl From<&str> for JsString {
    fn from(s: &str) -> JsString {
        JsString::from_str(s)
    }
}

impl From<String> for JsString {
    fn from(s: String) -> JsString {
        JsString::from_utf16(s.encode_utf16().collect())
    }
}

// ---------------------------------------------------------------------------
// Symbol
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct SymbolData {
    pub id: u64,
    pub description: Option<JsString>,
}

#[derive(Clone)]
pub struct Sym(pub Rc<SymbolData>);

impl PartialEq for Sym {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0) || self.0.id == other.0.id
    }
}
impl Eq for Sym {}

impl std::hash::Hash for Sym {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.id.hash(state);
    }
}

impl fmt::Debug for Sym {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0.description {
            Some(d) => write!(f, "Symbol({:?})", d.to_string_lossy()),
            None => write!(f, "Symbol()"),
        }
    }
}

// ---------------------------------------------------------------------------
// Property keys & properties
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum PropKey {
    Str(JsString),
    Sym(Sym),
}

impl PropKey {
    pub fn from_str(s: &str) -> PropKey {
        PropKey::Str(JsString::from_str(s))
    }

    pub fn to_js_string(&self) -> JsString {
        match self {
            PropKey::Str(s) => s.clone(),
            PropKey::Sym(s) => symbol_to_string(s),
        }
    }
}

pub fn symbol_to_string(sym: &Sym) -> JsString {
    let mut s = String::from("Symbol(");
    if let Some(d) = &sym.0.description {
        s.push_str(&d.to_string_lossy());
    }
    s.push(')');
    JsString::from_str(&s)
}

/// A property slot: either a data property or an accessor pair.
#[derive(Clone, Debug)]
pub struct Prop {
    pub value: Value,
    pub get: Option<Value>,
    pub set: Option<Value>,
    pub writable: bool,
    pub enumerable: bool,
    pub configurable: bool,
}

impl Prop {
    pub fn data(value: Value, writable: bool, enumerable: bool, configurable: bool) -> Prop {
        Prop {
            value,
            get: None,
            set: None,
            writable,
            enumerable,
            configurable,
        }
    }

    pub fn is_accessor(&self) -> bool {
        self.get.is_some() || self.set.is_some()
    }
}

/// Insertion-ordered property table (JS property iteration order needs it).
#[derive(Default)]
pub struct PropMap {
    entries: Vec<Option<(PropKey, Prop)>>,
    index: FxHashMap<PropKey, usize>,
    live: usize,
}

impl PropMap {
    pub fn new() -> PropMap {
        PropMap::default()
    }

    pub fn get(&self, key: &PropKey) -> Option<&Prop> {
        self.index.get(key).and_then(|i| {
            self.entries
                .get(*i)
                .and_then(|e| e.as_ref().map(|(_, p)| p))
        })
    }

    /// Hot-path read: returns only the data value (avoids cloning
    /// getter/setter Rc pairs on every property access).
    pub fn get_value(&self, key: &PropKey) -> Option<Value> {
        self.index.get(key).and_then(|i| {
            self.entries.get(*i).and_then(|e| {
                e.as_ref().and_then(|(_, p)| {
                    if p.is_accessor() {
                        None
                    } else {
                        Some(p.value.clone())
                    }
                })
            })
        })
    }

    pub fn get_mut(&mut self, key: &PropKey) -> Option<&mut Prop> {
        let i = self.index.get(key).copied()?;
        match self.entries.get_mut(i) {
            Some(Some((_, p))) => Some(p),
            _ => None,
        }
    }

    pub fn contains(&self, key: &PropKey) -> bool {
        self.get(key).is_some()
    }

    /// Insert or replace, keeping the original position on replace.
    pub fn set(&mut self, key: PropKey, prop: Prop) {
        if let Some(&i) = self.index.get(&key) {
            self.entries[i] = Some((key, prop));
        } else {
            let i = self.entries.len();
            self.entries.push(Some((key.clone(), prop)));
            self.index.insert(key, i);
            self.live += 1;
            if self.live * 2 < self.entries.len() {
                self.compact();
            }
        }
    }

    pub fn remove(&mut self, key: &PropKey) -> bool {
        if let Some(i) = self.index.remove(key) {
            self.entries[i] = None;
            self.live -= 1;
            true
        } else {
            false
        }
    }

    fn compact(&mut self) {
        let mut entries = Vec::with_capacity(self.live);
        let mut index = FxHashMap::with_capacity_and_hasher(self.live, Default::default());
        for e in self.entries.drain(..) {
            if let Some((k, p)) = e {
                let i = entries.len();
                index.insert(k.clone(), i);
                entries.push(Some((k, p)));
            }
        }
        self.entries = entries;
        self.index = index;
    }

    /// Keys in insertion order (not yet sorted by array index; callers do
    /// that per ECMA-262 OrdinaryOwnPropertyKeys when enumerating).
    pub fn keys(&self) -> Vec<PropKey> {
        self.entries
            .iter()
            .filter_map(|e| e.as_ref().map(|(k, _)| k.clone()))
            .collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&PropKey, &Prop)> {
        self.entries
            .iter()
            .filter_map(|e| e.as_ref().map(|(k, p)| (k, p)))
    }

    pub fn len(&self) -> usize {
        self.live
    }

    pub fn is_empty(&self) -> bool {
        self.live == 0
    }
}

// ---------------------------------------------------------------------------
// Object class tags & internal slots
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClassTag {
    InternalIter,
    Object,
    Array,
    Function,
    Error,
    // wrappers
    Boolean,
    Number,
    String,
    Symbol,
    BigInt,
    // exotic / builtin
    Map,
    Set,
    WeakMap,
    WeakSet,
    Date,
    RegExp,
    Promise,
    Generator,
    Arguments,
    Proxy,
}

/// Internal slots carried by specialized objects.
pub enum Slots {
    None,
    /// Function object (native or scripted).
    Function(FunctionData),
    /// Dense array elements live here; holes are None. Sparse keys spill
    /// into the property map.
    ArrayElements(RefCell<Vec<Option<Value>>>),
    Map(RefCell<Vec<(Value, Value)>>),
    Set(RefCell<Vec<Value>>),
    Date(f64),
    RegExp(RegExpData),
    Promise(RefCell<PromiseData>),
    Generator(RefCell<GeneratorData>),
    /// imported live binding: (target module env, exported name)
    ModuleBinding(RefCell<(Rc<crate::interp::Env>, String)>),
    /// engine-internal iterator: (values snapshot, position, done)
    InternalIter(RefCell<(Vec<Value>, usize)>),
    /// 惰性数组迭代器: (目标对象, kind 0=keys/1=values/2=entries, 当前索引)。
    /// 按需读取 length 与元素，避免对超大 length 一次性预分配导致 OOM，
    /// 也满足 ArrayIterator 规范中「next 时才读 length/元素」的副作用语义。
    ArrayIter(RefCell<(Obj, u8, usize)>),
}

pub struct FunctionData {
    pub name: JsString,
    pub length: u32,
    pub kind: FunctionKind,
}

pub enum FunctionKind {
    /// Native Rust function (like QuickJS's JS_CFUNC).
    Native(NativeFn),
    /// Scripted function with compiled bytecode.
    Scripted(ScriptedData),
    /// fn.prototype-wrapping bound function.
    Bound {
        target: Value,
        this: Value,
        args: Vec<Value>,
    },
}

pub type NativeFn = Rc<dyn Fn(&mut crate::realm::Context, Value, Vec<Value>) -> Result<Value, Value>>;

pub struct ScriptedData {
    pub code: Rc<crate::bytecode::FuncTemplate>,
    /// Captured environment (closure).
    pub env: Rc<crate::interp::Env>,
    /// `this` captured by arrow functions (None = use call-site this).
    pub arrow_this: Option<Value>,
    /// [[HomeObject]] for class methods (super access).
    pub home_obj: Option<Obj>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ThisMode {
    Normal,
    Arrow,
}

pub struct RegExpData {
    pub source: JsString,
    pub flags: JsString,
    pub program: crate::builtins::regexp::Program,
    /// cached code-point vector for the last subject string (spiders run
    /// exec loops over the same long input repeatedly)
    pub subject_cache: RefCell<Option<(JsString, Rc<Vec<char>>)>>,
}

pub enum PromiseState {
    Pending {
        reactions: Vec<crate::builtins::promise::ReactionEntry>,
    },
    Fulfilled(Value),
    Rejected(Value),
}

pub struct PromiseData {
    pub state: PromiseState,
    pub handled: bool,
}

/// Saved interpreter state for a suspended generator.
pub struct GeneratorData {
    pub state: GeneratorState,
    pub initial_frame: Option<crate::interp::Frame>,
}

pub enum GeneratorState {
    /// Not started yet.
    SuspendedStart,
    /// Suspended at a yield/await with saved frame.
    Suspended(Box<crate::interp::Frame>),
    Running,
    Completed {
        /// Value produced by a `return` out of the generator body.
        result: Option<Value>,
    },
}

// ---------------------------------------------------------------------------
// Object
// ---------------------------------------------------------------------------

pub struct Object {
    pub class: ClassTag,
    pub prototype: Option<Obj>,
    pub props: PropMap,
    pub slots: Slots,
    pub extensible: bool,
    /// Used by the (future) cycle collector.
    pub marked: bool,
}

#[derive(Clone)]
pub struct Obj(pub Rc<RefCell<Object>>);

impl Obj {
    pub fn new(object: Object) -> Obj {
        Obj(Rc::new(RefCell::new(object)))
    }

    pub fn ordinary(prototype: Option<Obj>, class: ClassTag) -> Obj {
        Obj::new(Object {
            class,
            prototype,
            props: PropMap::new(),
            slots: Slots::None,
            extensible: true,
            marked: false,
        })
    }

    pub fn ptr_eq(&self, other: &Obj) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    pub fn borrow(&self) -> std::cell::Ref<'_, Object> {
        self.0.borrow()
    }

    pub fn borrow_mut(&self) -> std::cell::RefMut<'_, Object> {
        self.0.borrow_mut()
    }
}

impl PartialEq for Obj {
    fn eq(&self, other: &Self) -> bool {
        self.ptr_eq(other)
    }
}

impl fmt::Debug for Obj {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let o = self.borrow();
        write!(f, "[object {:?}]", o.class)
    }
}

// ---------------------------------------------------------------------------
// Value
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(JsString),
    Symbol(Sym),
    Object(Obj),
}

impl Value {
    pub fn undefined() -> Value {
        Value::Undefined
    }

    pub fn null() -> Value {
        Value::Null
    }

    pub fn number(n: f64) -> Value {
        Value::Number(n)
    }

    pub fn int(n: i64) -> Value {
        Value::Number(n as f64)
    }

    pub fn str(s: &str) -> Value {
        Value::String(JsString::from_str(s))
    }

    pub fn string(s: JsString) -> Value {
        Value::String(s)
    }

    pub fn bool(b: bool) -> Value {
        Value::Bool(b)
    }

    pub fn object(o: Obj) -> Value {
        Value::Object(o)
    }

    /// Type string per `typeof`.
    pub fn type_of(&self) -> &'static str {
        match self {
            Value::Undefined => "undefined",
            Value::Null => "object",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Symbol(_) => "symbol",
            Value::Object(o) => {
                let ob = o.borrow();
                if ob.class == ClassTag::Function {
                    "function"
                } else {
                    "object"
                }
            }
        }
    }

    pub fn is_callable(&self) -> bool {
        match self {
            Value::Object(o) => o.borrow().class == ClassTag::Function,
            _ => false,
        }
    }

    pub fn is_constructor(&self) -> bool {
        // All script/native functions are constructors in this engine
        // (arrow functions are marked in FunctionData in the future).
        self.is_callable()
    }

    pub fn is_nullish(&self) -> bool {
        matches!(self, Value::Undefined | Value::Null)
    }

    pub fn is_undefined(&self) -> bool {
        matches!(self, Value::Undefined)
    }

    pub fn is_number(&self) -> bool {
        matches!(self, Value::Number(_))
    }

    pub fn is_string(&self) -> bool {
        matches!(self, Value::String(_))
    }

    pub fn as_number(&self) -> Option<f64> {
        match self {
            Value::Number(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_string(&self) -> Option<&JsString> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<Obj> {
        match self {
            Value::Object(o) => Some(o.clone()),
            _ => None,
        }
    }

    /// ToBoolean: only falsy values are false.
    pub fn to_boolean(&self) -> bool {
        match self {
            Value::Undefined | Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => *n != 0.0 && !n.is_nan(),
            Value::String(s) => !s.is_empty(),
            Value::Symbol(_) | Value::Object(_) => true,
        }
    }

    /// Strict equality (SameValueZero not required here).
    pub fn strict_equals(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Undefined, Value::Undefined) => true,
            (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => {
                if a.is_nan() || b.is_nan() {
                    false
                } else {
                    a == b || (a == &0.0 && b == &0.0)
                }
            }
            (Value::String(a), Value::String(b)) => a.strict_equals(b),
            (Value::Symbol(a), Value::Symbol(b)) => a == b,
            (Value::Object(a), Value::Object(b)) => a.ptr_eq(b),
            _ => false,
        }
    }

    /// SameValue (used by Object.is, defineProperty).
    pub fn same_value(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Number(a), Value::Number(b)) => {
                if a.is_nan() && b.is_nan() {
                    true
                } else {
                    a == b || (a == &0.0 && b == &0.0)
                }
            }
            (Value::Symbol(a), Value::Symbol(b)) => a == b,
            _ => self.strict_equals(other),
        }
    }

    /// SameValueZero (used by Map/Set/includes).
    pub fn same_value_zero(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Number(a), Value::Number(b)) => a == b || (a.is_nan() && b.is_nan()),
            _ => self.same_value(other),
        }
    }

    /// If this is a number value with an integral representation in u32/i64
    /// range, return it.
    pub fn to_array_index(&self) -> Option<u32> {
        match self {
            Value::Number(n) => {
                if *n >= 0.0 && n.fract() == 0.0 && *n <= u32::MAX as f64 {
                    Some(*n as u32).filter(|i| *i != u32::MAX)
                } else {
                    None
                }
            }
            Value::String(s) => s.array_index(),
            _ => None,
        }
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Undefined => write!(f, "undefined"),
            Value::Null => write!(f, "null"),
            Value::Bool(b) => write!(f, "{}", b),
            Value::Number(n) => write!(f, "{}", crate::builtins::number::number_to_string(*n)),
            Value::String(s) => write!(f, "{:?}", s.to_string_lossy()),
            Value::Symbol(_) => write!(f, "Symbol()"),
            Value::Object(o) => fmt::Debug::fmt(o, f),
        }
    }
}

// ---------------------------------------------------------------------------
// Number formatting (js_dtoa equivalent) lives with the Number builtin,
// but we re-export a helper here for Debug use.
// ---------------------------------------------------------------------------

pub mod numfmt {
    pub fn format_f64(n: f64) -> String {
        crate::builtins::number::number_to_string(n)
    }
}
