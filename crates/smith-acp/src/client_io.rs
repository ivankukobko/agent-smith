//! What smith asks of the client: reading and writing open files, running commands in its terminals, and approvals.

use super::*;

/// The client's file system and terminals, as far as it offers them.
pub(super) struct ClientEditor {
    cx: ConnectionTo<Client>,
    session_id: acp::SessionId,
    reads: bool,
    writes: bool,
    runs: bool,
    terminals: Terminals,
}

impl std::fmt::Debug for ClientEditor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientEditor")
            .field("session_id", &self.session_id.0)
            .field("reads", &self.reads)
            .field("writes", &self.writes)
            .field("runs", &self.runs)
            .finish_non_exhaustive()
    }
}

impl ClientEditor {
    /// `None` if the client offers neither files nor terminals.
    pub(super) fn new(
        cx: ConnectionTo<Client>,
        session_id: acp::SessionId,
        capabilities: &acp::ClientCapabilities,
        terminals: Terminals,
    ) -> Option<Self> {
        let editor = Self {
            cx,
            session_id,
            reads: capabilities.fs.read_text_file,
            writes: capabilities.fs.write_text_file,
            runs: capabilities.terminal,
            terminals,
        };
        (editor.reads || editor.writes || editor.runs).then_some(editor)
    }
}

const EDITOR_RPC_TIMEOUT: Duration = Duration::from_secs(30);

impl Editor for ClientEditor {
    fn reads(&self) -> bool {
        self.reads
    }

    fn writes(&self) -> bool {
        self.writes
    }

    fn runs(&self) -> bool {
        self.runs
    }

    fn read_text(&self, path: PathBuf) -> BoxFuture<'static, Result<String, String>> {
        let request = self
            .cx
            .send_request(acp::ReadTextFileRequest::new(self.session_id.clone(), path));
        Box::pin(async move {
            tokio::time::timeout(EDITOR_RPC_TIMEOUT, request.block_task())
                .await
                .map_err(|_| "editor fs/read_text_file timed out".to_owned())?
                .map(|r| r.content)
                .map_err(|e| e.to_string())
        })
    }

    fn write_text(&self, path: PathBuf, text: String) -> BoxFuture<'static, Result<(), String>> {
        let request = self.cx.send_request(acp::WriteTextFileRequest::new(
            self.session_id.clone(),
            path,
            text,
        ));
        Box::pin(async move {
            tokio::time::timeout(EDITOR_RPC_TIMEOUT, request.block_task())
                .await
                .map_err(|_| "editor fs/write_text_file timed out".to_owned())?
                .map(|_| ())
                .map_err(|e| e.to_string())
        })
    }

    fn run(&self, command: TerminalCommand) -> BoxFuture<'static, Result<TerminalOutput, String>> {
        let (cx, session_id, terminals) = (
            self.cx.clone(),
            self.session_id.clone(),
            self.terminals.clone(),
        );
        Box::pin(async move {
            let create = acp::CreateTerminalRequest::new(session_id.clone(), command.program)
                .args(command.args)
                .cwd(command.cwd)
                .output_byte_limit(command.output_limit);
            let terminal_id =
                tokio::time::timeout(EDITOR_RPC_TIMEOUT, cx.send_request(create).block_task())
                    .await
                    .map_err(|_| "editor terminal/create timed out".to_owned())?
                    .map_err(|e| e.to_string())?
                    .terminal_id;
            // Released however this ends, including when the call is dropped (timeout, cancellation):
            // releasing kills the command if it is still running.
            let _release = Release {
                cx: cx.clone(),
                session_id: session_id.clone(),
                terminal_id: terminal_id.clone(),
            };
            if let Some(call) = &command.call_id {
                lock(&terminals).insert(call.clone(), terminal_id.clone());
                let show = acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
                    call.clone(),
                    acp::ToolCallUpdateFields::new().content(vec![acp::ToolCallContent::Terminal(
                        acp::Terminal::new(terminal_id.clone()),
                    )]),
                ));
                let _ =
                    cx.send_notification(acp::SessionNotification::new(session_id.clone(), show));
            }
            let wait = cx.send_request(acp::WaitForTerminalExitRequest::new(
                session_id.clone(),
                terminal_id.clone(),
            ));
            let exited = tokio::time::timeout(command.timeout, wait.block_task()).await;
            let timed_out = exited.is_err();
            if timed_out {
                let kill = acp::KillTerminalRequest::new(session_id.clone(), terminal_id.clone());
                let _ =
                    tokio::time::timeout(EDITOR_RPC_TIMEOUT, cx.send_request(kill).block_task())
                        .await;
            }
            let output = tokio::time::timeout(
                EDITOR_RPC_TIMEOUT,
                cx.send_request(acp::TerminalOutputRequest::new(session_id, terminal_id))
                    .block_task(),
            )
            .await
            .map_err(|_| "editor terminal/output timed out".to_owned())?
            .map_err(|e| e.to_string())?;
            let status = output
                .exit_status
                .or_else(|| exited.ok().and_then(Result::ok).map(|r| r.exit_status));
            Ok(TerminalOutput {
                output: output.output,
                truncated: output.truncated,
                exit_code: status.as_ref().and_then(|s| s.exit_code),
                signal: status.and_then(|s| s.signal),
                timed_out,
            })
        })
    }
}

/// Releases a client terminal when dropped.
struct Release {
    cx: ConnectionTo<Client>,
    session_id: acp::SessionId,
    terminal_id: acp::TerminalId,
}

impl Drop for Release {
    fn drop(&mut self) {
        self.cx
            .send_request(acp::ReleaseTerminalRequest::new(
                self.session_id.clone(),
                self.terminal_id.clone(),
            ))
            .detach();
    }
}

const ALLOW_ONCE: &str = "allow_once";

const ALLOW_ALWAYS: &str = "allow_always";

const REJECT_ONCE: &str = "reject_once";

/// Asks the client's user with `session/request_permission`. "Always allow" lasts for the session and covers
/// the request's scope (a tool, or for commands the programs and subcommands such as `cargo test`); it is not
/// offered when the request has no scope. Persistent rules belong in policy config.
pub(super) struct ClientApprover {
    pub(super) cx: ConnectionTo<Client>,
    pub(super) session_id: acp::SessionId,
    pub(super) always: Arc<Mutex<HashSet<String>>>,
}

impl std::fmt::Debug for ClientApprover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientApprover")
            .field("session_id", &self.session_id.0)
            .finish_non_exhaustive()
    }
}

impl Approver for ClientApprover {
    fn approve(&self, request: ApprovalRequest) -> BoxFuture<'static, bool> {
        if request
            .scope
            .as_ref()
            .is_some_and(|scope| lock(&self.always).contains(scope))
        {
            return Box::pin(async { true });
        }
        let (cx, session_id, always) = (
            self.cx.clone(),
            self.session_id.clone(),
            self.always.clone(),
        );
        Box::pin(async move {
            let mut content = Vec::new();
            if !request.reason.is_empty() {
                content.push(acp::ToolCallContent::Content(acp::Content::new(
                    text_block(request.reason),
                )));
            }
            if let Some(preview) = request.preview {
                content.push(acp::ToolCallContent::Content(acp::Content::new(
                    text_block(fenced(&preview)),
                )));
            }
            let mut fields = acp::ToolCallUpdateFields::new()
                .title(request.title)
                .raw_input(request.input);
            if !content.is_empty() {
                fields = fields.content(content);
            }
            let tool_call = acp::ToolCallUpdate::new(request.id, fields);
            let mut options = vec![acp::PermissionOption::new(
                ALLOW_ONCE,
                "Allow",
                acp::PermissionOptionKind::AllowOnce,
            )];
            if let Some(scope) = &request.scope {
                options.push(acp::PermissionOption::new(
                    ALLOW_ALWAYS,
                    format!("Always allow {scope} in this session"),
                    acp::PermissionOptionKind::AllowAlways,
                ));
            }
            options.push(acp::PermissionOption::new(
                REJECT_ONCE,
                "Reject",
                acp::PermissionOptionKind::RejectOnce,
            ));
            let ask = acp::RequestPermissionRequest::new(session_id, tool_call, options);
            // Runs in the prompt's spawned task, never in the dispatch loop, so waiting here is safe.
            let response = match cx.send_request(ask).block_task().await {
                Ok(response) => response,
                Err(e) => {
                    eprintln!("smith acp: permission request failed: {e}");
                    return false;
                }
            };
            match response.outcome {
                acp::RequestPermissionOutcome::Selected(selected) => match &*selected.option_id.0 {
                    ALLOW_ONCE => true,
                    ALLOW_ALWAYS => {
                        if let Some(scope) = request.scope {
                            lock(&always).insert(scope);
                        }
                        true
                    }
                    _ => false,
                },
                _ => false,
            }
        })
    }
}
