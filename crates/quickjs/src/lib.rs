//! quickjs — a JavaScript engine written in pure Rust.
//!
//! This is a from-scratch rewrite of the QuickJS engine in Rust,
//! aiming to provide the same functionality: lexing, parsing,
//! bytecode compilation and a stack-machine interpreter with
//! the standard ECMAScript builtin libraries.
//!
//! Module layout mirrors the original C engine:
//! - `lexer`    ~ libregexp / quickjs lexical analysis
//! - `parser`   ~ quickjs parser (AST construction)
//! - `compiler` ~ bytecode generation (JSFunctionBytecode)
//! - `interp`   ~ the interpreter loop (js_op() dispatch)
//! - `builtins` ~ the standard library modules (js_array.c, js_json.c, ...)

pub mod value;
pub mod lexer;
pub mod parser;
pub mod ast;
pub mod ops;
pub mod compiler;
pub mod bytecode;
pub mod interp;
pub mod realm;
pub mod builtins;
pub mod error;

pub use error::{JsError, Exception};
pub use realm::Context;

pub use crate::value::Value;
