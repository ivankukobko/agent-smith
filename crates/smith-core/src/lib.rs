//! Agent loop, sessions, context management, limits and stuck detection (Phase 1).
//!
//! The core never touches a terminal; every frontend reaches it through ACP (see `docs/adr/0001-headless-core-acp.md`).

/// Why a session stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    /// The model finished its turn.
    EndTurn,
    /// The user or client cancelled.
    Cancelled,
    /// A configured limit was hit (name of the limit).
    LimitReached(&'static str),
    /// The stuck detector gave up (human-readable reason).
    Stuck(String),
}
