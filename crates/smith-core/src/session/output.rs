//! Tool output: secrets hidden first, then cut to what fits.

/// Which end of a long tool result to keep more of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keep {
    /// Two thirds from the start: files and search results, read from the top.
    MostlyHead,
    /// Two thirds from the end: command output, where builds and tests print their errors, their summary and
    /// the exit code last.
    MostlyTail,
}

/// Tool output as the model may see it: secrets hidden, then cut to `cap`. In that order, because a cut through a
/// secret (a PEM block's header, say) leaves the rest of it unrecognizable to the redactor.
pub(super) fn redact_and_cut(
    redactor: &smith_tools::Redactor,
    output: String,
    cap: usize,
    keep: Keep,
) -> String {
    cut_output(redactor.redact_owned(output), cap, keep)
}

/// `s` cut to about `max` bytes: its start and end, with a note in between. The cuts move to line breaks when
/// one is near, so the model doesn't see half lines.
pub(crate) fn cut_output(s: String, max: usize, keep: Keep) -> String {
    if s.len() <= max {
        return s;
    }
    let head = match keep {
        Keep::MostlyHead => max * 2 / 3,
        Keep::MostlyTail => max / 3,
    };
    let mut head_end = smith_util::floor_char_boundary(&s, head);
    if let Some(nl) = s[..head_end].rfind('\n')
        && nl >= head_end / 2
    {
        head_end = nl + 1;
    }
    let mut tail_start = smith_util::floor_char_boundary(&s, s.len() - (max - head)).max(head_end);
    let tail_len = s.len() - tail_start;
    if let Some(nl) = s[tail_start..].find('\n')
        && nl < tail_len / 2
    {
        tail_start += nl + 1;
    }
    let advice = match keep {
        Keep::MostlyHead => "ask for less, e.g. a line range",
        Keep::MostlyTail => {
            "to see it, run the command again with its output filtered, e.g. through grep"
        }
    };
    let head = &s[..head_end];
    let gap = if head.ends_with('\n') { "" } else { "\n" };
    format!(
        "{head}{gap}[... {} bytes omitted: output is limited to {max} bytes; {advice} ...]\n{}",
        tail_start - head_end,
        &s[tail_start..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_redacted_before_it_is_cut() {
        let body = "MIIEowIBAAKCAQEAsecretsecretsecret".repeat(40);
        let pem =
            format!("-----BEGIN RSA PRIVATE KEY-----\n{body}\n-----END RSA PRIVATE KEY-----\n");
        // Long enough that a cut to 200 bytes drops the PEM header from the kept head.
        let output = format!("{}{pem}", "x".repeat(150));
        let out = redact_and_cut(
            &smith_tools::Redactor::default(),
            output,
            200,
            Keep::MostlyHead,
        );
        assert!(!out.contains("secretsecret"), "{out}");
    }

    #[test]
    fn cut_output_keeps_head_and_tail() {
        assert_eq!(cut_output("short".into(), 10, Keep::MostlyHead), "short");
        let s: String = (0..100)
            .map(|i| char::from(b'a' + (i % 26) as u8))
            .collect();
        let t = cut_output(s.clone(), 30, Keep::MostlyHead);
        assert!(t.starts_with(&s[..20]), "{t}");
        assert!(t.ends_with(&s[90..]), "{t}");
        assert!(t.contains("[... 70 bytes omitted"), "{t}");
        let t = cut_output(s.clone(), 30, Keep::MostlyTail);
        assert!(t.starts_with(&format!("{}\n[...", &s[..10])), "{t}");
        assert!(t.ends_with(&s[80..]), "{t}");
        let multibyte = "é".repeat(50);
        let t = cut_output(multibyte, 31, Keep::MostlyTail);
        assert!(t.contains("omitted"));
    }

    /// Builds and tests print their failures, their summary and the exit code last: a long run's output keeps
    /// mostly its end, cut at line breaks.
    #[test]
    fn command_output_keeps_mostly_its_end_in_whole_lines() {
        let lines: Vec<String> = (1..=200).map(|i| format!("line {i:03} ........")).collect();
        let output = format!("{}\nFAILED (failures=1)\n[exit code 1]", lines.join("\n"));
        let t = cut_output(output, 600, Keep::MostlyTail);
        let kept: Vec<&str> = t.lines().collect();
        assert_eq!(kept[0], "line 001 ........");
        assert!(
            kept.ends_with(&["FAILED (failures=1)", "[exit code 1]"]),
            "{t}"
        );
        let (before, after) = t.split_once("omitted").expect("a note");
        assert!(after.len() > 2 * before.len(), "{t}");
        assert!(
            kept.iter()
                .filter(|l| l.starts_with("line "))
                .all(|l| l.len() == "line 001 ........".len()),
            "{t}"
        );
    }
}
