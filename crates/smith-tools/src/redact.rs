//! Best-effort secret redaction for tool output, before the model, the audit log or a frontend sees it.
//!
//! Two kinds of match: well-known token formats (high precision: prefixes and lengths that ordinary text and
//! code rarely have), and the exact values of secrets this process knows (its own secret-looking environment
//! variables, given by the caller). Neither finds every secret: a password in a config file looks like any
//! other string. See `docs/THREAT_MODEL.md`.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

/// Known token formats: (what it is, pattern).
const PATTERNS: &[(&str, &str)] = &[
    (
        "private key",
        r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|\z)",
    ),
    ("AWS access key", r"\b(?:AKIA|ASIA|ABIA|ACCA)[0-9A-Z]{16}\b"),
    (
        "AWS secret key",
        // No `\b` after the key: it ends in `/`, `+` or `=` about one time in twenty, and `\b` there needs a
        // word character next. A longer value loses its first 40 characters, which is fine.
        r#"(?i)\baws_?secret_?access_?key\b["']?\s*[:=]\s*["']?[A-Za-z0-9/+=]{40}"#,
    ),
    ("GitHub token", r"\bgh[pousr]_[A-Za-z0-9]{36,255}\b"),
    ("GitHub token", r"\bgithub_pat_[A-Za-z0-9_]{50,255}\b"),
    ("GitLab token", r"\bglpat-[A-Za-z0-9_-]{20,}\b"),
    ("Anthropic key", r"\bsk-ant-[A-Za-z0-9_-]{20,}"),
    (
        "OpenAI key",
        r"\bsk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{20,}",
    ),
    ("Slack token", r"\bxox[abposr]-[A-Za-z0-9-]{10,}"),
    (
        "Slack webhook",
        r"https://hooks\.slack\.com/(?:services|workflows)/[A-Za-z0-9/_-]+",
    ),
    ("Google API key", r"\bAIza[0-9A-Za-z_-]{35}\b"),
    (
        "Stripe key",
        r"\b(?:sk|rk)_(?:live|test)_[0-9A-Za-z]{16,}\b",
    ),
    ("Hugging Face token", r"\bhf_[A-Za-z0-9]{30,}\b"),
    ("npm token", r"\bnpm_[A-Za-z0-9]{36}\b"),
    ("PyPI token", r"\bpypi-AgEIcHlwaS5vcmc[A-Za-z0-9_-]{50,}"),
    (
        "JSON web token",
        r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
    ),
];

static COMPILED: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    PATTERNS
        .iter()
        .map(|(what, pattern)| (*what, Regex::new(pattern).expect("valid redaction pattern")))
        .collect()
});

/// Shortest known value worth matching exactly: shorter ones would hit ordinary words.
const MIN_VALUE_CHARS: usize = 12;

/// Replaces secrets in text with `[redacted: <what>]`.
#[derive(Debug, Clone)]
pub struct Redactor {
    enabled: bool,
    /// Exact secret values, longest first so one containing another is replaced whole.
    values: Vec<String>,
}

impl Default for Redactor {
    fn default() -> Self {
        Self::new()
    }
}

impl Redactor {
    /// Known token formats only.
    pub fn new() -> Self {
        Self {
            enabled: true,
            values: Vec::new(),
        }
    }

    /// Redacts nothing (`[policy] redact_secrets = false`).
    pub fn off() -> Self {
        Self {
            enabled: false,
            values: Vec::new(),
        }
    }

    /// Also replaces these exact values (too short ones are ignored).
    pub fn with_values(mut self, values: impl IntoIterator<Item = String>) -> Self {
        self.values.extend(
            values
                .into_iter()
                .filter(|v| v.chars().count() >= MIN_VALUE_CHARS && !v.trim().is_empty()),
        );
        self.values.sort_by_key(|v| std::cmp::Reverse(v.len()));
        self.values.dedup();
        self
    }

    /// Also replaces the values of this process's environment variables whose names say they hold a secret
    /// (`*_API_KEY`, `*_TOKEN`, `*SECRET*`, `*PASSWORD*`, …).
    pub fn with_secret_env(self) -> Self {
        let values: Vec<String> = std::env::vars()
            .filter(|(name, _)| secret_name(name))
            .map(|(_, value)| value)
            .collect();
        self.with_values(values)
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// `text` with the secrets it finds replaced.
    pub fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if !self.enabled {
            return Cow::Borrowed(text);
        }
        let mut out = Cow::Borrowed(text);
        for value in &self.values {
            if out.contains(value.as_str()) {
                out = Cow::Owned(out.replace(value.as_str(), "[redacted: secret value]"));
            }
        }
        for (what, regex) in COMPILED.iter() {
            let replaced = regex.replace_all(&out, |caps: &regex::Captures<'_>| {
                let found = &caps[0];
                // `sk-` + letters and dashes is prose (`sk-learn-compatible-estimators`); keys have digits.
                if *what == "OpenAI key" && !found.bytes().any(|b| b.is_ascii_digit()) {
                    found.to_owned()
                } else {
                    format!("[redacted: {what}]")
                }
            });
            if let Cow::Owned(replaced) = replaced {
                out = Cow::Owned(replaced);
            }
        }
        out
    }

    /// [`Self::redact`] for an owned string.
    pub fn redact_owned(&self, text: String) -> String {
        match self.redact(&text) {
            Cow::Borrowed(_) => text,
            Cow::Owned(redacted) => redacted,
        }
    }
}

/// Whether an environment variable's name says it holds a secret.
fn secret_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"]
        .iter()
        .any(|word| upper.contains(word))
        && !["KEYTIMEOUT", "KEYMAP", "TOKENIZERS_PARALLELISM"].contains(&upper.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(text: &str) -> String {
        Redactor::new().redact(text).into_owned()
    }

    #[test]
    fn known_token_formats_are_redacted() {
        let cases = [
            ("aws_access_key_id = AKIAIOSFODNN7EXAMPLE", "AWS access key"),
            (
                "aws_secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
                "AWS secret key",
            ),
            (
                "aws_secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKE/",
                "AWS secret key",
            ),
            (
                "AWS_SECRET_ACCESS_KEY=\"wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEK+=\"",
                "AWS secret key",
            ),
            (
                "token: ghp_0123456789abcdefghijABCDEFGHIJ012345",
                "GitHub token",
            ),
            (
                "github_pat_11ABCDEFG0123456789_abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVW",
                "GitHub token",
            ),
            ("glpat-abcdefghij0123456789", "GitLab token"),
            (
                "ANTHROPIC_API_KEY=sk-ant-api03-abcdefghijklmnopqrstuv",
                "Anthropic key",
            ),
            (
                "OPENAI_API_KEY=sk-proj-Ab3dEf5hIj7lMn9pQr1tUv3x",
                "OpenAI key",
            ),
            ("xoxb-1234567890-abcdefghij", "Slack token"),
            (
                "https://hooks.slack.com/services/T000/B000/XXXXXXXX",
                "Slack webhook",
            ),
            (
                "key=AIzaSyA-0123456789abcdefghijklmnopqrstu",
                "Google API key",
            ),
            ("sk_live_0123456789abcdefABCD", "Stripe key"),
            ("hf_abcdefghijklmnopqrstuvwxyz012345", "Hugging Face token"),
            ("npm_abcdefghijklmnopqrstuvwxyz0123456789", "npm token"),
            (
                "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
                "JSON web token",
            ),
        ];
        for (text, what) in cases {
            let out = r(text);
            assert!(
                out.contains(&format!("[redacted: {what}]")),
                "{text} -> {out}"
            );
            assert!(
                !out.contains("0123456789abcdef") || what == "AWS access key",
                "{out}"
            );
        }
        let key = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n-----END OPENSSH PRIVATE KEY-----\nafter";
        assert_eq!(r(key), "[redacted: private key]\nafter");
        // A key cut off by truncation is still hidden to the end.
        assert_eq!(
            r("x\n-----BEGIN RSA PRIVATE KEY-----\nMIIEow"),
            "x\n[redacted: private key]"
        );
    }

    #[test]
    fn ordinary_text_and_code_are_left_alone() {
        for text in [
            "let token = get_token();",
            "sk-learn is a library; task-list; desk-top",
            "sk-learn-compatible-estimators-and-pipelines",
            "AKIA is a prefix",
            "password = \"\"",
            "ghp_short",
            "commit 9f8e7d6c5b4a39281706f5e4d3c2b1a098765432",
            "eyJ alone",
        ] {
            assert_eq!(r(text), text);
        }
        assert!(matches!(Redactor::new().redact("plain"), Cow::Borrowed(_)));
    }

    #[test]
    fn known_values_are_replaced_and_can_be_turned_off() {
        let r = Redactor::new().with_values([
            "hunter2".to_owned(),
            "correct-horse-battery".to_owned(),
            "correct-horse-battery-staple".to_owned(),
        ]);
        assert_eq!(
            r.redact("pw correct-horse-battery-staple, short hunter2"),
            "pw [redacted: secret value], short hunter2"
        );
        let off = Redactor::off();
        let text = "ghp_0123456789abcdefghijABCDEFGHIJ012345";
        assert_eq!(off.redact(text), text);
    }

    #[test]
    fn secret_looking_names() {
        for name in [
            "OPENAI_API_KEY",
            "GITHUB_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "DB_PASSWORD",
            "my_secret",
        ] {
            assert!(secret_name(name), "{name}");
        }
        for name in [
            "PATH",
            "HOME",
            "KEYTIMEOUT",
            "TERM",
            "TOKENIZERS_PARALLELISM",
        ] {
            assert!(!secret_name(name), "{name}");
        }
    }
}
