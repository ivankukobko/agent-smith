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
use smith_core::{Mode, Session, SessionHost};

use crate::models::{self, Found};
use crate::setup::build_session_with;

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
        // An editor can't show smith's first-run picker: with no model set up, start on one that is there, and
        // save what the user picks in the editor's model menu.
        let unset = first_run_model(&opts)?;
        let mut built = build_session_with(
            &opts,
            client.approver,
            client.editor,
            servers,
            unset.as_ref(),
        )?;
        if let Some(found) = &unset {
            let detail = if found.detail.is_empty() {
                String::new()
            } else {
                format!(" ({})", found.detail)
            };
            built.notices.push(format!(
                "No model is set up yet, so this chat uses {}{detail}. Pick another in the model menu: the \
                 first one you pick is saved as the default.",
                found.id
            ));
        }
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
            controls: Some(Arc::new(Controls {
                host: built.models,
                save_choice: std::sync::atomic::AtomicBool::new(unset.is_some()),
            })),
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

/// When the config sets no model: the one to start with, found on this machine or through an API key in the
/// environment. An error says what to set up when there is none.
fn first_run_model(opts: &LoadOptions) -> Result<Option<Found>> {
    let config = crate::setup::load_config(opts)?.config;
    if config.default_model.is_some() {
        return Ok(None);
    }
    // `create` runs on a blocking thread of the server's runtime.
    let found = tokio::runtime::Handle::current().block_on(models::find(&config));
    match models::first_choice(&config, &found) {
        Some(found) => Ok(Some(found.clone())),
        None => Err(anyhow!(
            "No model is set up yet, and none was found. Start Ollama or LM Studio, or set ANTHROPIC_API_KEY, \
             OPENAI_API_KEY or GEMINI_API_KEY, then open a new chat. Or run `smith` in a terminal once to pick a \
             model or enter an API key."
        )),
    }
}

/// Model and mode switching for an editor: what `/model` and `/mode` do in the terminal UI.
struct Controls {
    host: Arc<crate::models::Switcher>,
    /// No model was set up: the first one the user picks becomes the default.
    save_choice: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for Controls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Controls")
    }
}

impl SessionControls for Controls {
    fn models(&self) -> BoxFuture<'static, Vec<(String, String)>> {
        let list = self.host.models();
        Box::pin(async move {
            list.await
                .into_iter()
                .map(|c| (c.label, c.detail))
                .collect()
        })
    }

    fn switch_model(&self, id: &str, session: &mut Session) -> Result<(), String> {
        self.host.switch_model(id, session)?;
        if self
            .save_choice
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            // The switch worked either way; saving is a convenience, so a failure is only logged.
            match self.host.save_default_model(id) {
                Ok(saved) => eprintln!("smith acp: {id} {saved}"),
                Err(e) => eprintln!("smith acp: couldn't save {id} as the default model: {e}"),
            }
        }
        Ok(())
    }

    fn model(&self) -> Option<String> {
        self.host.model()
    }

    fn new_notices(&self) -> Vec<String> {
        self.host.new_notices()
    }

    fn set_mode(&self, mode: &str, session: &mut Session) -> Result<(), String> {
        let mode = Mode::parse(mode).ok_or_else(|| format!("unknown mode {mode:?}"))?;
        self.host.set_mode(mode, session)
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
