//! AST definitions (ESTree-shaped, mirroring quickjs's JSParseNode).

use crate::value::JsString;

#[derive(Debug, Clone)]
pub struct Program {
    pub body: Vec<Stmt>,
    pub is_module: bool,
    /// Names exported by `export` for module linking (filled by parser).
    pub exports: Vec<ExportEntry>,
    /// Imports collected for module linking.
    pub imports: Vec<ImportEntry>,
}

/// One `import` clause entry.
#[derive(Debug, Clone)]
pub struct ImportEntry {
    pub module: String,
    /// None = side-effect import (`import "m"`).
    pub clause: Option<ImportClause>,
    pub line: u32,
}

#[derive(Debug, Clone)]
pub enum ImportClause {
    Default(String),
    Namespace(String), // * as name
    Named(Vec<(String, Option<String>)>), // (imported, local)
}

/// One `export` entry.
#[derive(Debug, Clone)]
pub struct ExportEntry {
    pub module: Option<String>,
    pub clause: ExportClause,
    pub line: u32,
}

#[derive(Debug, Clone)]
pub enum ExportClause {
    /// `export <declaration>` — carries the declaration statements.
    Decl(Vec<Stmt>),
    /// `export { a as b }` or `export { }`.
    Named(Vec<(String, Option<String>)>), // (local, exported)
    /// `export * [as ns] from "m"`.
    StarFrom(Option<String>, String),
    /// `export default <expr|function|class>` — carries the declaration and
    /// the local binding name ("default" for anonymous/expr forms).
    Default(Box<Stmt>, String),
}

#[derive(Debug, Clone)]
pub enum VarKind {
    Var,
    Let,
    Const,
}

#[derive(Debug, Clone)]
pub struct Declarator {
    pub pattern: Pattern,
    pub init: Option<Expr>,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Empty,
    Expr(Expr),
    Var(VarKind, Vec<Declarator>),
    Block(Vec<Stmt>),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    While(Expr, Box<Stmt>),
    DoWhile(Box<Stmt>, Expr),
    For {
        init: Option<ForHead>,
        test: Option<Expr>,
        update: Option<Expr>,
        body: Box<Stmt>,
    },
    ForInOf {
        head: ForInOfHead,
        body: Box<Stmt>,
    },
    Return(Option<Expr>),
    Break(Option<String>),
    Continue(Option<String>),
    Labeled(String, Box<Stmt>),
    Switch(Expr, Vec<SwitchCase>),
    Throw(Expr),
    Try {
        block: Vec<Stmt>,
        catch_param: Option<Pattern>,
        catch_block: Option<Vec<Stmt>>,
        finally_block: Option<Vec<Stmt>>,
    },
    Function(Box<FuncDecl>),
    Class(Box<ClassDecl>),
    Debugger,
}

#[derive(Debug, Clone)]
pub enum ForHead {
    Var(VarKind, Vec<Declarator>),
    LetConst(VarKind, Vec<Declarator>),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub enum ForInOfHead {
    /// (kind, pattern, iterable, await, is_for_in)
    Decl(VarKind, Pattern, Expr, bool, bool),
    Expr(Pattern, Expr, bool),
}

#[derive(Debug, Clone)]
pub struct SwitchCase {
    pub test: Option<Expr>, // None = default
    pub body: Vec<Stmt>,
}

#[derive(Debug, Clone)]
pub struct FuncDecl {
    pub name: String,
    pub params: Vec<Pattern>,
    pub body: FuncBody,
    pub is_async: bool,
    pub is_generator: bool,
}

#[derive(Debug, Clone)]
pub struct FuncBody {
    pub stmts: Vec<Stmt>,
}

#[derive(Debug, Clone)]
pub struct ClassDecl {
    pub name: Option<String>,
    pub extends: Option<Expr>,
    pub elements: Vec<ClassElement>,
}

#[derive(Debug, Clone)]
pub struct ClassElement {
    pub is_static: bool,
    pub key: ClassKey,
    pub kind: ClassMemberKind,
    pub function: Option<FuncDecl>,
    /// class field initializer
    pub field_init: Option<Expr>,
}

#[derive(Debug, Clone)]
pub enum ClassKey {
    Ident(String),
    Private(String),
    Expr(Expr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassMemberKind {
    Method,
    Getter,
    Setter,
    Field,
}

#[derive(Debug, Clone)]
pub enum Pattern {
    Ident(String),
    /// binding pattern with default: `a = init`
    Assign(Box<Pattern>, Expr),
    Array(Vec<Option<Pattern>>, Option<Box<Pattern>>), // elements (None = hole), rest
    Object(Vec<ObjPatProp>, Option<Box<Pattern>>),
    /// `...rest` in parameter lists
    Rest(Box<Pattern>),
}

#[derive(Debug, Clone)]
pub struct ObjPatProp {
    pub key: PatPropKey,
    pub value: Pattern,
}

#[derive(Debug, Clone)]
pub enum PatPropKey {
    /// shorthand `{ a }` → Ident binds "a" and reads member "a"
    Shorthand(String),
    /// `{ k: v }` where k is ident or string/number literal
    Static(String),
    /// `{ [expr]: v }`
    Computed(Expr),
}

#[derive(Debug, Clone)]
pub enum Expr {
    Ident(String),
    This,
    Number(f64),
    String(JsString),
    Bool(bool),
    Null,
    Regex { pattern: String, flags: String },
    Template(Vec<TplPart>),
    Array(Vec<Option<Expr>>), // None = hole
    Object(Vec<PropDef>),
    Spread(Box<Expr>),
    Function(Box<FuncDecl>),
    Arrow {
        params: Vec<Pattern>,
        body: Box<ArrowBody>,
        is_async: bool,
    },
    Class(Box<ClassDecl>),
    Call {
        callee: Box<Expr>,
        args: Vec<Arg>,
        /// `f?.()` — optional call
        optional: bool,
    },
    New(Box<Expr>, Vec<Arg>),
    Member {
        obj: Box<Expr>,
        prop: MemberProp,
        /// `a?.b`
        optional: bool,
    },
    /// Optional chaining group with whole-chain short-circuit:
    /// `a?.b(x).c` → base=a, links=[Call(x,opt), Member(c,opt=false)]
    OptChain {
        base: Box<Expr>,
        links: Vec<ChainLink>,
    },
    TaggedTemplate {
        tag: Box<Expr>,
        parts: Vec<TplPart>,
    },
    Assign(AssignOp, Box<Expr>, Box<Expr>),
    Update {
        op: UpdateOp,
        target: Box<Expr>,
        prefix: bool,
    },
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Logical(LogicalOp, Box<Expr>, Box<Expr>),
    Unary(UnaryOp, Box<Expr>),
    Conditional(Box<Expr>, Box<Expr>, Box<Expr>),
    Sequence(Vec<Expr>),
    Yield {
        star: bool,
        arg: Option<Box<Expr>>,
    },
    Await(Box<Expr>),
}

#[derive(Debug, Clone)]
pub enum Arg {
    Normal(Expr),
    Spread(Expr),
}

#[derive(Debug, Clone)]
pub enum MemberProp {
    /// `.name`
    Ident(String),
    /// `[expr]`
    Computed(Box<Expr>),
    /// `#private`
    Private(String),
}

#[derive(Debug, Clone)]
pub enum ChainLink {
    Member {
        prop: MemberProp,
        optional: bool,
    },
    Call {
        args: Vec<Arg>,
        optional: bool,
    },
}

#[derive(Debug, Clone)]
pub enum TplPart {
    /// cooked string literal value
    Lit(JsString),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub enum ArrowBody {
    Expr(Box<Expr>),
    Stmts(Vec<Stmt>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Eq,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Shl,
    Shr,
    UShr,
    BitAnd,
    BitOr,
    BitXor,
    LogicalAnd,
    LogicalOr,
    Nullish,
}

#[derive(Debug, Clone)]
pub struct PropDef {
    pub kind: PropKind,
    pub key: PropKeyInfo,
    pub value: Expr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropKind {
    Value,
    Shorthand,
    Method,
    Getter,
    Setter,
    Spread,
}

#[derive(Debug, Clone)]
pub enum PropKeyInfo {
    None,
    /// identifier or keyword key
    Str(String),
    /// string literal key
    StrLit(JsString),
    /// numeric literal key
    Num(f64),
    Computed(Expr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Shl,
    Shr,
    UShr,
    Lt,
    Gt,
    Le,
    Ge,
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    BitAnd,
    BitOr,
    BitXor,
    In,
    InstanceOf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalOp {
    And,
    Or,
    Nullish,
}

#[derive(Debug, Clone, Copy)]
pub enum UnaryOp {
    Neg,
    Plus,
    Not,
    BitNot,
    Typeof,
    Void,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateOp {
    Inc,
    Dec,
}
