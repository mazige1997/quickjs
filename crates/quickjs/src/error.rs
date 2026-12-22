//! Error types. JS exceptions are represented as `Value`s thrown through
//! `Result` (mirrors QuickJS's JS_EXCEPTION / JSValue error tag).

use crate::Value;

/// Rust-level engine error (parse/compile failures, misuse). At runtime,
/// JS exceptions flow as `Err(Value)` inside `JsResult`.
#[derive(Debug, Clone)]
pub struct JsError {
    pub kind: &'static str,
    pub message: String,
}

impl JsError {
    pub fn new(kind: &'static str, message: impl Into<String>) -> JsError {
        JsError {
            kind,
            message: message.into(),
        }
    }

    pub fn syntax(message: impl Into<String>) -> JsError {
        JsError::new("SyntaxError", message)
    }

    pub fn internal(message: impl Into<String>) -> JsError {
        JsError::new("InternalError", message)
    }
}

impl std::fmt::Display for JsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}

impl std::error::Error for JsError {}

/// The result type for JS operations that can throw: `Err` carries the
/// thrown JS value (a JSObject Error, string, etc.).
pub type JsResult<T> = Result<T, Value>;

/// Alias kept for API symmetry with QuickJS's JSValue exception tag.
pub type Exception = Value;
