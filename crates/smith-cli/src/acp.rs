//! `smith acp`: serve the Agent Client Protocol on stdio, for editors.
//!
//! stdout carries protocol frames only; everything else goes to stderr, which editors show in their logs.

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use futures_util::future::BoxFuture;
use smith_acp::{ClientIo, NewSession, SessionControls, SessionFactory};
use smith_config::LoadOptions;
use smith_core::Session;
use smith_tui::Host;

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
    fn create(&self, cwd: &Path, client: ClientIo) -> Result<NewSession> {
        let opts = LoadOptions {
            cwd: cwd.to_owned(),
            ..self.base.clone()
        };
        let servers = client.mcp_servers.into_iter().map(editor_server).collect();
        let built = build_session(&opts, client.approver, client.editor, servers)?;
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
            store: built.models.sessions.clone(),
            model: built.model,
            controls: Some(Arc::new(Controls(built.models))),
        })
    }

    fn state_dir(&self) -> Option<std::path::PathBuf> {
        crate::setup::state_dir()
    }

    fn workspace_root(&self, cwd: &Path) -> std::path::PathBuf {
        let root = smith_core::find_workspace_root(cwd);
        dunce::canonicalize(&root).unwrap_or(root)
    }
}

/// Model and mode switching for an editor: what `/model` and `/mode` do in the terminal UI.
struct Controls(Arc<crate::models::Switcher>);

impl std::fmt::Debug for Controls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Controls")
    }
}

impl SessionControls for Controls {
    fn models(&self) -> BoxFuture<'static, Vec<(String, String)>> {
        let list = self.0.models();
        Box::pin(async move {
            list.await
                .into_iter()
                .map(|c| (c.label, c.detail))
                .collect()
        })
    }

    fn switch_model(&self, id: &str, session: &mut Session) -> Result<(), String> {
        Host::switch_model(&*self.0, id, session)
    }

    fn set_mode(&self, mode: &str, session: &mut Session) -> Result<(), String> {
        let mode = smith_tui::Mode::parse(mode).ok_or_else(|| format!("unknown mode {mode:?}"))?;
        Host::set_mode(&*self.0, mode, session)
    }
}

/// An editor's server as smith runs it: local ones sandboxed without network, remote ones never auto-approved.
fn editor_server(server: smith_acp::EditorMcpServer) -> smith_mcp::ServerConfig {
    match server {
        smith_acp::EditorMcpServer::Stdio {
            name,
            command,
            args,
            env,
        } => smith_mcp::ServerConfig {
            name,
            transport: smith_mcp::ServerTransport::Stdio {
                command,
                args,
                env,
                network: false,
            },
        },
        smith_acp::EditorMcpServer::Http { name, url, headers } => smith_mcp::ServerConfig {
            name,
            transport: smith_mcp::ServerTransport::Http {
                url,
                headers,
                client_id: None,
                scopes: Vec::new(),
                auto_approve: false,
            },
        },
    }
}
