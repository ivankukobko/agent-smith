//! `smith` with no command: the interactive terminal UI.

use std::io::{self, IsTerminal};
use std::process::ExitCode;

use anyhow::{Result, bail};
use smith_config::LoadOptions;

use crate::setup::{Built, build_session};

pub(crate) fn run(opts: &LoadOptions) -> Result<ExitCode> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!("the interactive UI needs a terminal; for scripts and pipes use `smith exec`");
    }
    let (approver, approvals) = smith_tui::approvals();
    let Built {
        session,
        model,
        approval,
        root,
        notices,
    } = build_session(opts, approver, None, Vec::new())?;
    let status = smith_tui::Status {
        model,
        approval: approval.to_string(),
        root: shorten_home(&root.display().to_string()),
        ..smith_tui::Status::default()
    };
    smith_tui::run(session, approvals, status, notices)?;
    Ok(ExitCode::SUCCESS)
}

/// `/Users/me/src/app` → `~/src/app`.
fn shorten_home(path: &str) -> String {
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"));
    match home {
        Ok(home) if !home.is_empty() && path.starts_with(&home) => {
            format!("~{}", &path[home.len()..])
        }
        _ => path.to_owned(),
    }
}
