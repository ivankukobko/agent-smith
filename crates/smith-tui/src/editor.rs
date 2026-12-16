//! External `$VISUAL` / `$EDITOR` prompt editing without spawning a shell.

/// Splits an editor command line (from `$VISUAL` / `$EDITOR`) into program + arguments, respecting single and
/// double quotes without spawning a shell.
fn split_command_words(cmd: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, q @ ('\'' | '"')) => quote = Some(q),
            (None, '\\') => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

/// Opens `initial` in `$VISUAL` or `$EDITOR` using a private temp file and returns the edited text (`Ok(None)`
/// when unchanged).
pub(crate) fn edit_in_editor(initial: &str) -> Result<Option<String>, String> {
    let editor = std::env::var("VISUAL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("EDITOR")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .ok_or_else(|| "set $VISUAL or $EDITOR to edit prompts in an external editor".to_owned())?;
    edit_with_command(&editor, initial)
}

fn edit_with_command(editor_cmd: &str, initial: &str) -> Result<Option<String>, String> {
    use std::io::Write;
    let words = split_command_words(editor_cmd);
    let Some((program, args)) = words.split_first() else {
        return Err("set $VISUAL or $EDITOR to edit prompts in an external editor".into());
    };
    let mut tmp = tempfile::Builder::new()
        .prefix("smith-prompt-")
        .suffix(".md")
        .tempfile()
        .map_err(|e| format!("couldn't create temp file: {e}"))?;
    tmp.write_all(initial.as_bytes())
        .and_then(|()| tmp.flush())
        .map_err(|e| format!("couldn't write temp file: {e}"))?;
    let path = tmp.into_temp_path();
    let status = std::process::Command::new(program)
        .args(args)
        .arg(&path)
        .status()
        .map_err(|e| format!("couldn't start {program}: {e}"))?;
    if !status.success() {
        return Err(format!("{program} exited with {status}"));
    }
    let mut edited =
        std::fs::read_to_string(&path).map_err(|e| format!("couldn't read edited prompt: {e}"))?;
    // Most editors append a trailing newline; strip one if the original prompt didn't end with one.
    if !initial.ends_with('\n') {
        if edited.ends_with("\r\n") {
            edited.truncate(edited.len() - 2);
        } else if edited.ends_with('\n') {
            edited.pop();
        }
    }
    if edited == initial {
        Ok(None)
    } else {
        Ok(Some(edited))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_editor_command_words() {
        assert_eq!(split_command_words("code --wait"), ["code", "--wait"]);
        assert_eq!(
            split_command_words(r#""/Applications/My Editor" -w 'a b'"#),
            ["/Applications/My Editor", "-w", "a b"]
        );
        assert!(split_command_words("   ").is_empty());
    }
}
