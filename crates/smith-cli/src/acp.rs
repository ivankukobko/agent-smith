//! `smith acp`: serve the Agent Client Protocol on stdio, for editors.
//!
//! stdout carries protocol frames only; everything else goes to stderr, which editors show in their logs.

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use smith_acp::{ClientIo, NewSession, SessionFactory};
use smith_config::LoadOptions;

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
