//! Detects a model repeating the same tool call.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    Ok,
    /// Repeated `n` times: tell the model to change approach.
    Nudge(u64),
    /// Repeated `n` times despite the nudge: stop.
    GiveUp(u64),
}

#[derive(Debug)]
pub(crate) struct StuckDetector {
    threshold: u64,
    last: Option<String>,
    repeats: u64,
}

impl StuckDetector {
    /// `threshold == 0` disables detection.
    pub(crate) fn new(threshold: u64) -> Self {
        Self {
            threshold,
            last: None,
            repeats: 0,
        }
    }

    pub(crate) fn observe(&mut self, name: &str, input: &Value) -> Verdict {
        let signature = format!("{name}\u{0}{}", canonical(input));
        if self.last.as_deref() == Some(signature.as_str()) {
            self.repeats += 1;
        } else {
            self.last = Some(signature);
            self.repeats = 1;
        }
        match self.threshold {
            0 => Verdict::Ok,
            t if self.repeats >= t.saturating_mul(2) => Verdict::GiveUp(self.repeats),
            t if self.repeats >= t => Verdict::Nudge(self.repeats),
            _ => Verdict::Ok,
        }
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

    #[test]
    fn nudges_then_gives_up_and_resets_on_change() {
        let mut d = StuckDetector::new(2);
        let a_reordered: Value =
            serde_json::from_str(r#"{"x":1,"path":"a","n":{"b":2,"a":1}}"#).expect("json");
        let a = json!({"path": "a", "x": 1, "n": {"a": 1, "b": 2}});
        assert_eq!(d.observe("read", &a), Verdict::Ok);
        assert_eq!(d.observe("read", &a_reordered), Verdict::Nudge(2));
        assert_eq!(d.observe("read", &a), Verdict::Nudge(3));
        assert_eq!(d.observe("read", &a), Verdict::GiveUp(4));
        assert_eq!(d.observe("grep", &a), Verdict::Ok);
        assert_eq!(d.observe("grep", &json!({})), Verdict::Ok);
        let mut off = StuckDetector::new(0);
        for _ in 0..10 {
            assert_eq!(off.observe("read", &a), Verdict::Ok);
        }
    }
}
