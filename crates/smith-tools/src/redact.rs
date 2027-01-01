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
    ("Google access token", r"\bya29\.[0-9A-Za-z_-]{20,}"),
    (
        "Amazon Bedrock key",
        r"\b(?:ABSK[A-Za-z0-9+/]{40,}|bedrock-api-key-[A-Za-z0-9+/]{40,})=*",
    ),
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
        // Longest first; equal ones next to each other, for `dedup`.
        self.values
            .sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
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

/// Longest run of text without a line break that is held back before it is shown; a longer one is cut, keeping
/// [`TAIL_KEEP`] bytes so a token that straddles the cut can still be matched.
const MAX_LINE_HOLD: usize = 8 * 1024;
const TAIL_KEEP: usize = 1024;
/// Most text held while a private key block is open. Past this, live output stops for the rest of the stream;
/// the final result is still redacted in full.
const MAX_HELD: usize = 1024 * 1024;

/// Redacts live output as it arrives in chunks. A secret can straddle two chunks, so text that might still be
/// the start of one is held back until more arrives (or until [`Self::finish`]). Matches don't cross line
/// breaks, so text up to the last line break is safe to show; a private key block is held whole until its END
/// line. Long unbroken runs are cut with a tail kept, so a token longer than [`TAIL_KEEP`] can still show a
/// fragment on screen. The final result is always redacted in full.
#[derive(Debug)]
pub struct StreamRedactor {
    redactor: Redactor,
    pending: String,
    /// Set when a private key block ran past [`MAX_HELD`] without its END line.
    gave_up: bool,
}

impl StreamRedactor {
    pub fn new(redactor: Redactor) -> Self {
        Self {
            redactor,
            pending: String::new(),
            gave_up: false,
        }
    }

    /// Adds a raw chunk and returns the redacted text that is safe to show now (possibly empty).
    pub fn push(&mut self, chunk: &str) -> String {
        if !self.redactor.enabled() {
            return chunk.to_owned();
        }
        if self.gave_up {
            return String::new();
        }
        self.pending.push_str(chunk);
        let cut = self.safe_cut();
        if self.gave_up {
            self.pending.clear();
            return String::new();
        }
        if cut == 0 {
            return String::new();
        }
        let head: String = self.pending.drain(..cut).collect();
        self.redactor.redact_owned(head)
    }

    /// The text still held back, redacted. Call once the stream has ended.
    pub fn finish(&mut self) -> String {
        if self.gave_up || !self.redactor.enabled() {
            self.pending.clear();
            return String::new();
        }
        let rest = std::mem::take(&mut self.pending);
        self.redactor.redact_owned(rest)
    }

    /// Byte offset in `pending` up to which text can be shown.
    fn safe_cut(&mut self) -> usize {
        let text = &self.pending;
        let mut cut = text.rfind(['\n', '\r']).map_or(0, |i| i + 1);
        let mut open_key = false;
        // A private key block without its END line must stay whole: the redactor only replaces the block once
        // it can see the END line (or the end of the text).
        if let Some(begin) = text.rfind("-----BEGIN ") {
            let block = &text[begin..];
            if block.contains("PRIVATE KEY-----") && !block.contains("-----END ") {
                if text.len() - begin > MAX_HELD {
                    self.gave_up = true;
                    return 0;
                }
                cut = cut.min(begin);
                open_key = true;
            }
        }
        if !open_key && text.len() - cut > MAX_LINE_HOLD {
            let mut target = text.len().saturating_sub(TAIL_KEEP);
            while !text.is_char_boundary(target) {
                target -= 1;
            }
            cut = cut.max(target);
        }
        cut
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
            ("ya29.a0AfB_byC-abcdefghijklmnop", "Google access token"),
            (
                "ABSKQmVkcm9ja0FQSUtleS1hYmNkZWZnaGlqa2xtbm9wcXJzdHV2d3h5eg==",
                "Amazon Bedrock key",
            ),
            (
                "bedrock-api-key-YmVkcm9jay5hbWF6b25hd3MuY29tLz9BY3Rpb249Q2FsbFdpdGg=",
                "Amazon Bedrock key",
            ),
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

    /// Pushes `chunks` through a stream redactor and returns everything that was shown, in order.
    fn stream(redactor: Redactor, chunks: &[&str]) -> String {
        let mut s = StreamRedactor::new(redactor);
        let mut shown = String::new();
        for chunk in chunks {
            shown.push_str(&s.push(chunk));
        }
        shown.push_str(&s.finish());
        shown
    }

    #[test]
    fn a_token_split_across_chunks_is_still_redacted() {
        let token = format!("ghp_{}", "a".repeat(36));
        let (head, tail) = token.split_at(10);
        let shown = stream(Redactor::new(), &["token: ", head, tail, " done\n"]);
        assert_eq!(shown, "token: [redacted: GitHub token] done\n");
        assert!(!shown.contains("ghp_"), "{shown}");
    }

    #[test]
    fn a_token_split_after_a_line_break_is_still_redacted() {
        let shown = stream(
            Redactor::new(),
            &["line one\nsk-ant-", "api03-", "abcdefghijklmnop\nlast"],
        );
        assert_eq!(shown, "line one\n[redacted: Anthropic key]\nlast");
    }

    #[test]
    fn a_private_key_split_across_chunks_is_hidden_whole() {
        let shown = stream(
            Redactor::new(),
            &[
                "before\n-----BEGIN RSA PRIVATE KEY-----\nMIIBOgIBAAJB",
                "AKz\n-----END RSA PRIVATE KEY-----\nafter\n",
            ],
        );
        assert_eq!(shown, "before\n[redacted: private key]\nafter\n");
    }

    #[test]
    fn an_unfinished_private_key_is_hidden_at_the_end() {
        let shown = stream(
            Redactor::new(),
            &["-----BEGIN OPENSSH PRIVATE KEY-----\nMIIB\n"],
        );
        assert!(!shown.contains("MIIB"), "{shown}");
    }

    #[test]
    fn an_open_private_key_stops_live_output_past_the_limit() {
        let mut s = StreamRedactor::new(Redactor::new());
        assert_eq!(s.push("-----BEGIN RSA PRIVATE KEY-----\n"), "");
        let body = "M".repeat(MAX_HELD + 1);
        assert_eq!(s.push(&body), "");
        assert_eq!(s.push("more\n"), "");
        assert_eq!(s.finish(), "");
    }

    #[test]
    fn no_text_is_lost_in_long_lines() {
        let input = format!("{}\nend", "x".repeat(3 * MAX_LINE_HOLD + 7));
        let chunks: Vec<String> = input
            .as_bytes()
            .chunks(999)
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .collect();
        let refs: Vec<&str> = chunks.iter().map(String::as_str).collect();
        assert_eq!(stream(Redactor::new(), &refs), input);
    }

    #[test]
    fn long_non_ascii_lines_are_cut_on_character_boundaries() {
        let input = "é".repeat(MAX_LINE_HOLD);
        assert_eq!(stream(Redactor::new(), &[&input]), input);
    }

    #[test]
    fn disabled_redaction_passes_chunks_through_at_once() {
        let mut s = StreamRedactor::new(Redactor::off());
        assert_eq!(s.push("ghp_partial"), "ghp_partial");
        assert_eq!(s.finish(), "");
    }
}
