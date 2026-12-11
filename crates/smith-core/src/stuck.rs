//! Detects a model going in circles within one prompt:
//! - the same tool call repeated (`read a, read a, read a`);
//! - the same few calls repeated in a cycle (`edit, test, edit, test`: an edit and its revert, say);
//! - failing calls that keep producing the same error, whatever their arguments;
//! - the same text written before each turn's tool calls.
//!
//! Each signal counts repetitions; at `threshold` the model gets a nudge with the tool result, at twice that
//! the prompt stops.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    Ok,
    /// Tell the model to change approach; the text says what was repeated.
    Nudge(String),
    /// Repeated despite the nudge: stop.
    GiveUp(String),
}

impl Verdict {
    /// The more serious of two verdicts.
    pub(crate) fn or(self, other: Verdict) -> Verdict {
        match (&self, &other) {
            (Verdict::GiveUp(_), _) => self,
            (_, Verdict::GiveUp(_)) => other,
            (Verdict::Nudge(_), _) => self,
            _ => other,
        }
    }
}

/// Longest cycle of calls looked for.
const MAX_PERIOD: usize = 3;
/// Characters of an error compared: enough to tell errors apart, not so many that a counter in it matters less.
const ERROR_CHARS: usize = 2000;

#[derive(Debug)]
pub(crate) struct StuckDetector {
    threshold: u64,
    /// Recent call signatures, oldest first.
    calls: Vec<String>,
    last_error: Option<String>,
    errors: u64,
    last_text: Option<String>,
    texts: u64,
}

impl StuckDetector {
    /// `threshold == 0` disables detection.
    pub(crate) fn new(threshold: u64) -> Self {
        Self {
            threshold,
            calls: Vec::new(),
            last_error: None,
            errors: 0,
            last_text: None,
            texts: 0,
        }
    }

    fn verdict(&self, n: u64, message: impl FnOnce() -> String) -> Verdict {
        match self.threshold {
            0 => Verdict::Ok,
            t if n >= t.saturating_mul(2) => Verdict::GiveUp(message()),
            t if n >= t => Verdict::Nudge(message()),
            _ => Verdict::Ok,
        }
    }

    /// A tool call, before its result is known.
    pub(crate) fn observe(&mut self, name: &str, input: &Value) -> Verdict {
        self.calls.push(format!("{name}\u{0}{}", canonical(input)));
        let keep = usize::try_from(self.threshold.saturating_mul(2))
            .unwrap_or(usize::MAX)
            .saturating_mul(MAX_PERIOD)
            .max(2 * MAX_PERIOD);
        if self.calls.len() > keep {
            self.calls.drain(..self.calls.len() - keep);
        }
        let same = self.repeats(1);
        if same >= 2 {
            return self.verdict(same, || {
                format!("{name} was called {same} times in a row with identical arguments")
            });
        }
        for period in 2..=MAX_PERIOD {
            let cycles = self.repeats(period);
            if cycles >= 2 {
                let names: Vec<&str> = self.calls[self.calls.len() - period..]
                    .iter()
                    .map(|s| s.split('\u{0}').next().unwrap_or(""))
                    .collect();
                return self.verdict(cycles, || {
                    format!(
                        "the same {period} tool calls ({}) were repeated {cycles} times over",
                        names.join(", ")
                    )
                });
            }
        }
        Verdict::Ok
    }

    /// How many times the last `period` calls repeat back to back at the end (1 if they don't). For a period
    /// over 1, a cycle made of one call repeated doesn't count (that's the period-1 case).
    fn repeats(&self, period: usize) -> u64 {
        let n = self.calls.len();
        if n < period {
            return 0;
        }
        let cycle = &self.calls[n - period..];
        if period > 1 && cycle.iter().all(|c| *c == cycle[0]) {
            return 1;
        }
        let mut k = 1;
        while n >= (k + 1) * period && self.calls[n - (k + 1) * period..n - k * period] == *cycle {
            k += 1;
        }
        k as u64
    }

    /// A tool call's result.
    pub(crate) fn observe_result(&mut self, is_error: bool, output: &str) -> Verdict {
        if !is_error {
            self.last_error = None;
            self.errors = 0;
            return Verdict::Ok;
        }
        let error: String = output.trim().chars().take(ERROR_CHARS).collect();
        if self.last_error.as_ref() == Some(&error) {
            self.errors += 1;
        } else {
            self.last_error = Some(error);
            self.errors = 1;
        }
        let n = self.errors;
        self.verdict(n, || {
            format!("the last {n} tool calls failed with the same error")
        })
    }

    /// The text the model wrote in a turn that also called tools.
    pub(crate) fn observe_text(&mut self, text: &str) -> Verdict {
        let text = text.trim();
        if text.is_empty() {
            return Verdict::Ok;
        }
        if self.last_text.as_deref() == Some(text) {
            self.texts += 1;
        } else {
            self.last_text = Some(text.to_owned());
            self.texts = 1;
        }
        let n = self.texts;
        self.verdict(n, || {
            format!("the model wrote the same text {n} turns in a row")
        })
    }
}

/// `value` with object keys sorted at every level, so key order never makes equal inputs look different.
/// (serde_json keeps insertion order when any crate in the build enables its `preserve_order` feature.)
fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(k, v)| (k.clone(), canonical(v)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn kind(v: &Verdict) -> &'static str {
        match v {
            Verdict::Ok => "ok",
            Verdict::Nudge(_) => "nudge",
            Verdict::GiveUp(_) => "give up",
        }
    }

    #[test]
    fn nudges_then_gives_up_and_resets_on_change() {
        let mut d = StuckDetector::new(2);
        let a_reordered: Value =
            serde_json::from_str(r#"{"x":1,"path":"a","n":{"b":2,"a":1}}"#).expect("json");
        let a = json!({"path": "a", "x": 1, "n": {"a": 1, "b": 2}});
        assert_eq!(d.observe("read", &a), Verdict::Ok);
        assert_eq!(
            d.observe("read", &a_reordered),
            Verdict::Nudge("read was called 2 times in a row with identical arguments".into())
        );
        assert_eq!(kind(&d.observe("read", &a)), "nudge");
        assert_eq!(kind(&d.observe("read", &a)), "give up");
        assert_eq!(d.observe("grep", &a), Verdict::Ok);
        assert_eq!(d.observe("grep", &json!({})), Verdict::Ok);
        let mut off = StuckDetector::new(0);
        for _ in 0..10 {
            assert_eq!(off.observe("read", &a), Verdict::Ok);
            assert_eq!(off.observe_result(true, "boom"), Verdict::Ok);
        }
    }

    #[test]
    fn cycles_of_calls_are_caught() {
        let mut d = StuckDetector::new(3);
        let edit = json!({"path": "a", "old": "x", "new": "y"});
        let revert = json!({"path": "a", "old": "y", "new": "x"});
        let mut seen = Vec::new();
        for _ in 0..6 {
            seen.push(kind(&d.observe("edit_file", &edit)));
            seen.push(kind(&d.observe("edit_file", &revert)));
        }
        // A B | A B (2 cycles) | A B (3: nudge) … | 6 cycles: give up.
        assert_eq!(
            seen,
            [
                "ok", "ok", "ok", "ok", "ok", "nudge", "nudge", "nudge", "nudge", "nudge", "nudge",
                "give up"
            ]
        );
        // Period 3: edit, build, test, edit, build, test, …
        let mut d = StuckDetector::new(2);
        let calls = [
            ("edit", json!(1)),
            ("shell", json!("build")),
            ("shell", json!("test")),
        ];
        let verdicts: Vec<_> = (0..2)
            .flat_map(|_| calls.iter())
            .map(|(n, i)| d.observe(n, i))
            .collect();
        assert!(
            matches!(&verdicts[5], Verdict::Nudge(m) if m.contains("3 tool calls (edit, shell, shell)")),
            "{verdicts:?}"
        );
        // Different calls never trip it.
        let mut d = StuckDetector::new(2);
        for i in 0..20 {
            assert_eq!(d.observe("read", &json!(i)), Verdict::Ok);
        }
    }

    #[test]
    fn the_same_error_from_different_calls_is_caught() {
        let mut d = StuckDetector::new(2);
        assert_eq!(d.observe_result(true, "old_string not found"), Verdict::Ok);
        assert_eq!(
            kind(&d.observe_result(true, "old_string not found\n")),
            "nudge"
        );
        assert_eq!(d.observe_result(false, "ok"), Verdict::Ok);
        assert_eq!(d.observe_result(true, "old_string not found"), Verdict::Ok);
        assert_eq!(d.observe_result(true, "another error"), Verdict::Ok);
    }

    #[test]
    fn repeated_text_is_caught() {
        let mut d = StuckDetector::new(2);
        assert_eq!(d.observe_text("Let me check the file."), Verdict::Ok);
        assert_eq!(d.observe_text(""), Verdict::Ok);
        assert_eq!(kind(&d.observe_text("Let me check the file.  ")), "nudge");
        assert_eq!(kind(&d.observe_text("Let me check the file.")), "nudge");
        assert_eq!(kind(&d.observe_text("Let me check the file.")), "give up");
        assert_eq!(d.observe_text("Something new."), Verdict::Ok);
    }

    #[test]
    fn the_worse_verdict_wins() {
        let nudge = Verdict::Nudge("n".into());
        let stop = Verdict::GiveUp("g".into());
        assert_eq!(Verdict::Ok.or(nudge.clone()), nudge);
        assert_eq!(nudge.clone().or(stop.clone()), stop);
        assert_eq!(stop.clone().or(nudge), stop);
    }
}
