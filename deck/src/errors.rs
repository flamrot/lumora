//! The one error type an action can fail with. `code` is part of the wire
//! protocol (the phone picks its message by it), so the set is closed.

use serde::Serialize;

/// Wire codes. Keep in step with `docs/DECK.md`.
pub const CODES: [&str; 7] =
    ["not-found", "unavailable", "missing-dependency", "permission", "timeout", "invalid", "failed"];

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ActionError {
    pub code: &'static str,
    /// One plain sentence for the user.
    pub message: String,
    /// What to do about it, if anything.
    pub hint: Option<String>,
}

impl ActionError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        debug_assert!(CODES.contains(&code));
        Self { code, message: message.into(), hint: None }
    }
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
    pub fn failed(message: impl Into<String>) -> Self {
        Self::new("failed", message)
    }
}

impl std::fmt::Display for ActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for ActionError {}

pub type ActionResult = Result<(), ActionError>;
