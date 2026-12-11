//! Notifications: a desktop notification (OSC 9) or the terminal bell when a prompt finishes or an approval is
//! waiting, while the terminal isn't in front.

use std::sync::Arc;
use std::time::Duration;

use smith_config::{NotificationsConfig, NotifyMethod, NotifyWhen};

/// Without focus reports, only prompts at least this long notify (you probably looked away).
pub const LONG_PROMPT: Duration = Duration::from_secs(20);
/// Longer messages are cut.
const MAX_MESSAGE_CHARS: usize = 120;

/// Where notifications go: the terminal (stdout) in the app, a buffer in tests.
pub type Sink = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone)]
pub struct Notifier {
    when: NotifyWhen,
    desktop: bool,
    /// Whether the terminal is in front: `None` until it reports focus (not every terminal does).
    pub focused: Option<bool>,
    sink: Sink,
}

impl std::fmt::Debug for Notifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Notifier")
            .field("when", &self.when)
            .field("desktop", &self.desktop)
            .field("focused", &self.focused)
            .finish_non_exhaustive()
    }
}

impl Notifier {
    /// `env` reads environment variables, to tell which terminal this is.
    pub fn new(
        config: NotificationsConfig,
        env: impl Fn(&str) -> Option<String>,
        sink: Sink,
    ) -> Self {
        let desktop = match config.method {
            NotifyMethod::Desktop => true,
            NotifyMethod::Bell => false,
            NotifyMethod::Auto => shows_desktop_notifications(&env),
        };
        Self {
            when: config.when,
            desktop,
            focused: None,
            sink,
        }
    }

    /// Writes notifications to the terminal.
    pub fn to_terminal(config: NotificationsConfig) -> Self {
        Self::new(
            config,
            |k| std::env::var(k).ok(),
            Arc::new(|seq: &str| {
                use std::io::Write;
                let mut out = std::io::stdout();
                let _ = out.write_all(seq.as_bytes());
                let _ = out.flush();
            }),
        )
    }

    /// Notifies with `message` if the settings and focus say so; `ran` is how long the work behind it has run.
    pub fn notify(&self, message: &str, ran: Duration) {
        let due = match self.when {
            NotifyWhen::Never => false,
            NotifyWhen::Always => true,
            NotifyWhen::Unfocused => match self.focused {
                Some(focused) => !focused,
                None => ran >= LONG_PROMPT,
            },
        };
        if due {
            (self.sink)(&self.sequence(message));
        }
    }

    fn sequence(&self, message: &str) -> String {
        if !self.desktop {
            return "\x07".into();
        }
        // Control characters would end the sequence early or reach the terminal raw.
        let mut text: String = message
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(MAX_MESSAGE_CHARS)
            .collect();
        if message.chars().count() > MAX_MESSAGE_CHARS {
            text.push('…');
        }
        format!("\x1b]9;{text}\x07")
    }
}

/// Terminals that show OSC 9 as a desktop notification. Inside tmux or screen the sequence wouldn't reach the
/// terminal, and some terminals use OSC 9 for something else (ConEmu, Windows Terminal: progress), so: the bell.
fn shows_desktop_notifications(env: &impl Fn(&str) -> Option<String>) -> bool {
    if env("TMUX").is_some() || env("STY").is_some() {
        return false;
    }
    let program = env("TERM_PROGRAM").unwrap_or_default();
    matches!(program.as_str(), "iTerm.app" | "WezTerm" | "ghostty")
        || env("KITTY_WINDOW_ID").is_some()
        || env("TERM").is_some_and(|t| t.contains("kitty") || t.contains("ghostty"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn notifier(
        when: NotifyWhen,
        method: NotifyMethod,
        env: &[(&str, &str)],
    ) -> (Notifier, Arc<Mutex<Vec<String>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = sent.clone();
        let env: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect();
        let n = Notifier::new(
            NotificationsConfig { when, method },
            move |k| env.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone()),
            Arc::new(move |s: &str| log.lock().expect("lock").push(s.to_owned())),
        );
        (n, sent)
    }

    #[test]
    fn notifies_when_unfocused_or_after_long_prompts() {
        let (mut n, sent) = notifier(
            NotifyWhen::Unfocused,
            NotifyMethod::Auto,
            &[("TERM_PROGRAM", "iTerm.app")],
        );
        n.notify("quick", Duration::from_secs(1));
        n.notify("long", LONG_PROMPT);
        n.focused = Some(true);
        n.notify("in front", LONG_PROMPT);
        n.focused = Some(false);
        n.notify("away\x1b]evil\x07", Duration::ZERO);
        assert_eq!(
            *sent.lock().expect("lock"),
            ["\x1b]9;long\x07", "\x1b]9;away ]evil \x07"]
        );
    }

    #[test]
    fn picks_the_bell_where_desktop_notifications_may_not_show() {
        for env in [
            vec![("TERM_PROGRAM", "Apple_Terminal")],
            vec![("TERM_PROGRAM", "iTerm.app"), ("TMUX", "/tmp/t,1,0")],
            vec![],
        ] {
            let (n, sent) = notifier(NotifyWhen::Always, NotifyMethod::Auto, &env);
            n.notify("done", Duration::ZERO);
            assert_eq!(*sent.lock().expect("lock"), ["\x07"], "{env:?}");
        }
        let (n, sent) = notifier(NotifyWhen::Never, NotifyMethod::Desktop, &[]);
        n.notify("done", LONG_PROMPT);
        assert!(sent.lock().expect("lock").is_empty());
        let (n, sent) = notifier(
            NotifyWhen::Always,
            NotifyMethod::Desktop,
            &[("KITTY_WINDOW_ID", "1")],
        );
        n.notify(&"x".repeat(200), Duration::ZERO);
        assert_eq!(
            sent.lock().expect("lock")[0].chars().count(),
            4 + MAX_MESSAGE_CHARS + 2
        );
    }
}
