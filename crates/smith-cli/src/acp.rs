//! `smith acp`: serve the Agent Client Protocol on stdio, for editors.
//!
//! stdout carries protocol frames only; everything else goes to stderr, which editors show in their logs.

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use smith_acp::{NewSession, SessionFactory};
use smith_config::LoadOptions;
use smith_core::Approver;

use crate::setup::build_session;

pub(crate) fn run(opts: &LoadOptions) -> Result<ExitCode> {
    let factory = Arc::new(CliFactory { base: opts.clone() });
    eprintln!(
        "smith acp {}: serving ACP v1 on stdio",
        env!("CARGO_PKG_VERSION")
    );
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime
        .block_on(smith_acp::serve_stdio(factory))
        .map_err(|e| anyhow!("ACP connection failed: {e}"))?;
    Ok(ExitCode::SUCCESS)
}

/// Loads config for each session's directory, so per-project config and trust apply as in `smith exec`.
/// `--model` and `--approval` given to `smith acp` apply to every session.
struct CliFactory {
    base: LoadOptions,
}

impl SessionFactory for CliFactory {
    fn create(&self, cwd: &Path, approver: Arc<dyn Approver>) -> Result<NewSession> {
        let opts = LoadOptions {
            cwd: cwd.to_owned(),
            ..self.base.clone()
        };
        let built = build_session(&opts, approver)?;
        eprintln!(
            "smith acp: new session · {} · {} · {}",
            built.model,
            built.approval,
            built.root.display()
        );
        for notice in &built.notices {
            eprintln!("smith acp: {notice}");
        }
        Ok(NewSession {
            session: built.session,
            notices: built.notices,
        })
    }
}
