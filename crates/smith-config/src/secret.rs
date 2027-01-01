//! Secret references. Config files never hold secret values, only pointers to them.

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Where a secret lives. Written in config as `"${env:NAME}"` or `"keyring:NAME"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretRef {
    /// An environment variable of the agent process.
    Env(String),
    /// An entry in the OS credential store, service `agent-smith` (see [`crate::keyring`]).
    Keyring(String),
}

/// A resolved secret. Its `Debug` output is redacted so it can't leak through logs.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// The secret value. Call only at the point of use (e.g. building an HTTP header).
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SecretError {
    #[error(
        "secrets must not be written into config files; use \"${{env:NAME}}\" or \"keyring:NAME\" instead"
    )]
    NotAReference,
    #[error("invalid environment variable name {0:?}")]
    BadEnvName(String),
    #[error("keyring name must not be empty")]
    EmptyKeyringName,
    #[error("environment variable {0} is not set")]
    EnvMissing(String),
    #[error(
        "keyring:{0} is not in the OS keyring (service agent-smith); add it with `smith secret set {0}`"
    )]
    KeyringMissing(String),
    #[error("keyring:{name}: {error}")]
    Keyring { name: String, error: String },
}

fn valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

impl SecretRef {
    /// Resolves the reference. `env` looks up environment variables (injected for testability).
    pub fn resolve_with(
        &self,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Secret, SecretError> {
        match self {
            SecretRef::Env(name) => env(name)
                .filter(|v| !v.is_empty())
                .map(Secret)
                .ok_or_else(|| SecretError::EnvMissing(name.clone())),
            SecretRef::Keyring(name) => match crate::keyring::get(name) {
                Ok(Some(value)) if !value.is_empty() => Ok(Secret(value)),
                Ok(_) => Err(SecretError::KeyringMissing(name.clone())),
                Err(error) => Err(SecretError::Keyring {
                    name: name.clone(),
                    error,
                }),
            },
        }
    }

    /// Resolves against the real process environment.
    pub fn resolve(&self) -> Result<Secret, SecretError> {
        self.resolve_with(|name| std::env::var(name).ok())
    }
}

/// Resolves a value that is a whole `keyring:NAME` reference, or text with `${env:NAME}` references in it
/// (`"Bearer ${env:TOKEN}"`). Text without references is returned as it is.
pub fn expand_secrets(
    value: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Secret, SecretError> {
    expand_secrets_with(value, |reference| reference.resolve_with(&env))
}

/// [`expand_secrets`], with `resolve` turning each reference into its value.
pub fn expand_secrets_with(
    value: &str,
    resolve: impl Fn(&SecretRef) -> Result<Secret, SecretError>,
) -> Result<Secret, SecretError> {
    if value.starts_with("keyring:") {
        return resolve(&value.parse()?);
    }
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find("${env:") {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let end = after.find('}').ok_or(SecretError::NotAReference)?;
        let reference: SecretRef = after[..=end].parse()?;
        out.push_str(resolve(&reference)?.expose());
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(Secret(out))
}

impl FromStr for SecretRef {
    type Err = SecretError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if let Some(name) = s
            .strip_prefix("${env:")
            .and_then(|rest| rest.strip_suffix('}'))
        {
            return if valid_env_name(name) {
                Ok(SecretRef::Env(name.to_owned()))
            } else {
                Err(SecretError::BadEnvName(name.to_owned()))
            };
        }
        if let Some(name) = s.strip_prefix("keyring:") {
            return if name.trim().is_empty() {
                Err(SecretError::EmptyKeyringName)
            } else {
                Ok(SecretRef::Keyring(name.to_owned()))
            };
        }
        Err(SecretError::NotAReference)
    }
}

impl fmt::Display for SecretRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SecretRef::Env(name) => write!(f, "${{env:{name}}}"),
            SecretRef::Keyring(name) => write!(f, "keyring:{name}"),
        }
    }
}

impl Serialize for SecretRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for SecretRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for SecretRef {
    fn schema_name() -> Cow<'static, str> {
        "SecretRef".into()
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "description": "A reference to a secret, never the secret itself: \"${env:NAME}\" or \"keyring:NAME\".",
            "pattern": r"^(\$\{env:[A-Za-z_][A-Za-z0-9_]*\}|keyring:.+)$"
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_expand_env_references() {
        let env = |k: &str| (k == "TOKEN").then(|| "t0k".to_owned());
        assert_eq!(
            expand_secrets("Bearer ${env:TOKEN}", env)
                .expect("expand")
                .expose(),
            "Bearer t0k"
        );
        assert_eq!(
            expand_secrets("plain", env).expect("plain").expose(),
            "plain"
        );
        assert_eq!(
            expand_secrets("x ${env:MISSING}", env),
            Err(SecretError::EnvMissing("MISSING".into()))
        );
        assert!(expand_secrets("x ${env:TOKEN", env).is_err());
    }

    #[test]
    fn parses_references_and_rejects_literals() {
        assert_eq!(
            "${env:OPENAI_API_KEY}".parse(),
            Ok(SecretRef::Env("OPENAI_API_KEY".into()))
        );
        assert_eq!(
            "keyring:anthropic".parse(),
            Ok(SecretRef::Keyring("anthropic".into()))
        );
        assert_eq!(
            "sk-live-123".parse::<SecretRef>(),
            Err(SecretError::NotAReference)
        );
        assert_eq!(
            "${env:1BAD}".parse::<SecretRef>(),
            Err(SecretError::BadEnvName("1BAD".into()))
        );
        assert_eq!(
            "keyring: ".parse::<SecretRef>(),
            Err(SecretError::EmptyKeyringName)
        );
    }

    #[test]
    fn keyring_references_resolve_from_the_store() {
        crate::keyring::use_mock_store();
        let r = SecretRef::Keyring("secret-test-provider".into());
        assert_eq!(
            r.resolve(),
            Err(SecretError::KeyringMissing("secret-test-provider".into()))
        );
        crate::keyring::set("secret-test-provider", "sk-from-keyring").expect("set");
        assert_eq!(
            r.resolve().map(|s| s.expose().to_owned()),
            Ok("sk-from-keyring".into())
        );
        assert_eq!(
            expand_secrets("keyring:secret-test-provider", |_| None).map(|s| s.expose().to_owned()),
            Ok("sk-from-keyring".into())
        );
        assert_eq!(crate::keyring::delete("secret-test-provider"), Ok(true));
        assert_eq!(crate::keyring::delete("secret-test-provider"), Ok(false));
        assert!(r.resolve().is_err());
    }

    #[test]
    fn display_round_trips() {
        for s in ["${env:A_B}", "keyring:x"] {
            assert_eq!(
                s.parse::<SecretRef>().map(|r| r.to_string()),
                Ok(s.to_owned())
            );
        }
    }

    #[test]
    fn resolves_env_and_redacts_debug() {
        let r = SecretRef::Env("KEY".into());
        let secret = r.resolve_with(|n| (n == "KEY").then(|| "s3cret".to_owned()));
        let secret = secret.expect("resolves");
        assert_eq!(secret.expose(), "s3cret");
        assert!(!format!("{secret:?}").contains("s3cret"));
        assert_eq!(
            r.resolve_with(|_| None),
            Err(SecretError::EnvMissing("KEY".into()))
        );
        assert_eq!(
            r.resolve_with(|_| Some(String::new())),
            Err(SecretError::EnvMissing("KEY".into()))
        );
    }
}
