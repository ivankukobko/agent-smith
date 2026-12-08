//! Workspace trust, stored in the *user* config directory and pinned to the project file's hash.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ConfigError;

/// File name of the trust store inside the user config directory.
pub const TRUST_FILE: &str = "trust.toml";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustStore {
    #[serde(default, rename = "workspace")]
    pub workspaces: Vec<TrustedWorkspace>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedWorkspace {
    /// Canonical path of the workspace root (the directory holding `.agent-smith/`).
    pub path: PathBuf,
    /// SHA-256 of `.agent-smith/config.toml` at the time it was trusted.
    pub sha256: String,
}

/// Hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl TrustStore {
    /// Loads the store; a missing file is an empty store.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).map_err(|e| ConfigError::Parse {
                path: path.to_owned(),
                message: e.to_string(),
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(ConfigError::Io {
                path: path.to_owned(),
                source,
            }),
        }
    }

    /// True if `root` is trusted *and* the project file still has the trusted hash.
    pub fn is_trusted(&self, root: &Path, sha256: &str) -> bool {
        self.workspaces
            .iter()
            .any(|w| w.path == root && w.sha256 == sha256)
    }

    /// Trusts `root` at `sha256`, replacing any earlier entry for that path.
    pub fn trust(&mut self, root: &Path, sha256: &str) {
        self.revoke(root);
        self.workspaces.push(TrustedWorkspace {
            path: root.to_owned(),
            sha256: sha256.to_owned(),
        });
    }

    /// Removes `root`. Returns whether it was present.
    pub fn revoke(&mut self, root: &Path) -> bool {
        let before = self.workspaces.len();
        self.workspaces.retain(|w| w.path != root);
        before != self.workspaces.len()
    }

    /// Writes the store atomically (temp file + rename), readable only by the user on Unix.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let io = |source| ConfigError::Io {
            path: path.to_owned(),
            source,
        };
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(dir).map_err(io)?;
        let text = toml::to_string_pretty(self).map_err(|e| ConfigError::Invalid {
            path: Some(path.to_owned()),
            problems: vec![e.to_string()],
        })?;
        let tmp = path.with_extension("toml.tmp");
        {
            let mut file = fs::File::create(&tmp).map_err(io)?;
            restrict_permissions(&file).map_err(io)?;
            file.write_all(
                b"# Managed by `smith trust`. Workspaces listed here may widen permissions.\n",
            )
            .and_then(|()| file.write_all(text.as_bytes()))
            .and_then(|()| file.sync_all())
            .map_err(io)?;
        }
        fs::rename(&tmp, path).map_err(io)
    }
}

#[cfg(unix)]
fn restrict_permissions(file: &fs::File) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict_permissions(_file: &fs::File) -> std::io::Result<()> {
    // %APPDATA% is per-user already; explicit ACLs come with the Windows work in Phase 6.
    Ok(())
}
