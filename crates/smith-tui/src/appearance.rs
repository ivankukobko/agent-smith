//! Terminal appearance: `NO_COLOR` and light vs. dark background detection, and the color palette derived from it.

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier, Style};
use smith_config::ApprovalMode;

use crate::app::Mode;

/// Terminal color capabilities detected at startup (defaults to dark background with colors enabled).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Appearance {
    /// `NO_COLOR` is set and non-empty: render with text modifiers only (bold, italic, reversed, dim).
    pub no_color: bool,
    /// A light terminal background (detected from `COLORFGBG`, such as `0;15` or `0;7`).
    pub light: bool,
}

impl Appearance {
    /// Detects appearance from the process environment (`NO_COLOR`, `COLORFGBG`).
    pub fn from_env() -> Self {
        Self::detect(|k| std::env::var(k).ok())
    }

    /// Detects appearance from an environment lookup function (testable without mutating process env).
    pub fn detect(env: impl Fn(&str) -> Option<String>) -> Self {
        let no_color = env("NO_COLOR").is_some_and(|v| !v.is_empty());
        let light = env("COLORFGBG").is_some_and(|v| is_light_colorfgbg(&v));
        Self { no_color, light }
    }
}

/// Parses `COLORFGBG` (`"fg;bg"` or `"fg;extra;bg"`): ANSI background 7 (white) or 15 (bright white) indicates a
/// light terminal theme.
fn is_light_colorfgbg(value: &str) -> bool {
    let Some(bg) = value.rsplit(';').next() else {
        return false;
    };
    matches!(bg.trim().parse::<u8>(), Ok(7 | 15))
}

/// Semantic colors used by the UI, adapted to dark vs. light terminals and `NO_COLOR`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Palette {
    pub no_color: bool,
    pub light: bool,
    pub accent: Color,
    pub dim: Color,
    pub warn: Color,
    pub ok: Color,
    pub err: Color,
    pub info: Color,
    pub code: Color,
    pub user_band: Color,
}

impl From<Appearance> for Palette {
    fn from(a: Appearance) -> Self {
        if a.light {
            Self {
                no_color: a.no_color,
                light: true,
                accent: Color::Indexed(30),
                dim: Color::Indexed(242),
                warn: Color::Indexed(130),
                ok: Color::Indexed(28),
                err: Color::Indexed(160),
                info: Color::Indexed(25),
                code: Color::Indexed(130),
                user_band: Color::Indexed(254),
            }
        } else {
            Self {
                no_color: a.no_color,
                light: false,
                accent: Color::Cyan,
                dim: Color::DarkGray,
                warn: Color::Yellow,
                ok: Color::Green,
                err: Color::Red,
                info: Color::Blue,
                code: Color::Yellow,
                user_band: Color::Indexed(236),
            }
        }
    }
}

impl Palette {
    pub fn accent(self) -> Style {
        Style::new().fg(self.accent)
    }

    pub fn dim(self) -> Style {
        Style::new().fg(self.dim)
    }

    /// Style for highlighted selections (active tab, selected completion row). Uses reverse video under `NO_COLOR`
    /// so selection stays unmistakable without color.
    pub fn selection(self) -> Style {
        if self.no_color {
            Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            let fg = if self.light {
                Color::White
            } else {
                Color::Black
            };
            Style::new().fg(fg).bg(self.accent).bold()
        }
    }

    /// Background band behind the user's prompt in the transcript.
    pub fn user_band(self) -> Style {
        if self.no_color {
            Style::new().add_modifier(Modifier::BOLD)
        } else {
            Style::new().bg(self.user_band)
        }
    }

    /// Color-coded style for the approval/plan mode badge in the status line.
    pub fn mode_style(self, mode: Mode) -> Style {
        match mode {
            Mode::Plan => Style::new().fg(self.accent).bold(),
            Mode::Approval(ApprovalMode::ReadOnly) => Style::new().fg(self.info).bold(),
            Mode::Approval(ApprovalMode::Ask) => Style::new().fg(self.ok),
            Mode::Approval(ApprovalMode::AutoEdit) => Style::new().fg(self.warn).bold(),
            Mode::Approval(ApprovalMode::Auto) => Style::new().fg(self.err).bold(),
        }
    }
}

/// Clears all foreground and background colors in `buf` while keeping text modifiers (bold, italic, reversed, etc.).
pub(crate) fn strip_colors(buf: &mut Buffer) {
    for cell in &mut buf.content {
        cell.set_fg(Color::Reset);
        cell.set_bg(Color::Reset);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_no_color_and_light_background() {
        let env = |pairs: &[(&str, &str)]| {
            let pairs: Vec<(String, String)> = pairs
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect();
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| key == k)
                    .map(|(_, v)| v.clone())
            }
        };
        assert_eq!(Appearance::detect(env(&[])), Appearance::default());
        assert_eq!(
            Appearance::detect(env(&[("NO_COLOR", "")])),
            Appearance::default(),
            "empty NO_COLOR does not disable color"
        );
        assert!(Appearance::detect(env(&[("NO_COLOR", "1")])).no_color);
        assert!(Appearance::detect(env(&[("COLORFGBG", "0;15")])).light);
        assert!(Appearance::detect(env(&[("COLORFGBG", "0;default;7")])).light);
        assert!(!Appearance::detect(env(&[("COLORFGBG", "15;0")])).light);
        assert!(!Appearance::detect(env(&[("COLORFGBG", "15;8")])).light);
    }

    #[test]
    fn light_palette_uses_light_user_band() {
        let dark = Palette::from(Appearance::default());
        let light = Palette::from(Appearance {
            no_color: false,
            light: true,
        });
        assert_eq!(dark.user_band, Color::Indexed(236));
        assert_eq!(light.user_band, Color::Indexed(254));
        let mono = Palette::from(Appearance {
            no_color: true,
            light: false,
        });
        assert!(mono.selection().add_modifier.contains(Modifier::REVERSED));
        assert_eq!(mono.user_band().bg, None);
    }
}
