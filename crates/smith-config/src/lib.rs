//! Layered TOML configuration for agent-smith.
//!
//! - Layers: defaults → system → user → project → env → flags ([`load`]).
//! - Unknown keys are errors; secrets are references only ([`SecretRef`]).
//! - A project file is untrusted until `smith trust`; until then it can only narrow permissions
//!   (see `docs/adr/0005-project-rules-only-narrow.md`).

use std::path::PathBuf;

pub mod keyring;
mod known;
mod load;
mod model;
mod secret;
mod trust;
mod util;

pub use known::{KnownModel, LongContextPrice, known_model};
pub use load::{
    CONFIG_FILE, CliOverrides, ENV_APPROVAL, ENV_CONFIG_DIR, ENV_MODEL, ENV_STATE_DIR, Layer,
    LayerKind, LoadOptions, LoadedConfig, PROJECT_DIR, ProjectInfo, default_state_dir,
    default_system_file, default_user_dir, find_project, load, validate_user_layer,
};
pub use model::{
    ApprovalMode, AutoCompact, CONFIG_VERSION, CommandRules, CompactionConfig, Config, Effort,
    HookConfig, HookEvent, Limits, McpConfig, McpOAuthConfig, McpServerConfig, ModelInfo,
    NotificationsConfig, NotifyMethod, NotifyWhen, PathRules, PolicyConfig, ProviderConfig,
    ProviderKind, SandboxConfig, SandboxLimits, SandboxMode, SessionsConfig, ToolLoading, WebRules,
    WireApi, mcp_url_allowed,
};
pub use secret::{Secret, SecretError, SecretRef, expand_secrets};
pub use trust::{TRUST_FILE, TrustStore, TrustedWorkspace, sha256_hex};
pub use util::{
    ceil_char_boundary, floor_char_boundary, hex_encode, now_millis, now_millis_u64, now_nanos,
    now_secs, truncate_bytes, truncate_chars,
};

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{}: {source}", .path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{}: {message}", .path.display())]
    Parse { path: PathBuf, message: String },
    #[error(
        "{}: config version {found} is newer than this build supports ({supported}); upgrade agent-smith",
        .path.display()
    )]
    TooNew {
        path: PathBuf,
        found: i64,
        supported: u32,
    },
    #[error("{}invalid configuration:\n  - {}", fmt_prefix(.path.as_ref()), .problems.join("\n  - "))]
    Invalid {
        path: Option<PathBuf>,
        problems: Vec<String>,
    },
}

fn fmt_prefix(path: Option<&PathBuf>) -> String {
    path.map(|p| format!("{}: ", p.display()))
        .unwrap_or_default()
}

/// JSON Schema for `config.toml`, for editor completion (Taplo, Even Better TOML).
pub fn json_schema() -> serde_json::Value {
    let mut schema = serde_json::to_value(schemars::schema_for!(Config)).unwrap_or_default();
    if let Some(obj) = schema.as_object_mut() {
        obj.insert("title".into(), "agent-smith config.toml".into());
    }
    schema
}
