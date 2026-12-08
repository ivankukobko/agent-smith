//! The single policy choke point every tool call passes through (Phases 1 and 3).
//!
//! See `docs/adr/0004-os-sandboxing-and-policy-choke-point.md` and `docs/adr/0005-project-rules-only-narrow.md`.

/// The outcome of authorizing one tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Run without asking (still inside the sandbox where one exists).
    Allow,
    /// Ask the user through the client (ACP `session/request_permission`).
    Ask,
    /// Refuse and tell the model why.
    Deny,
}
