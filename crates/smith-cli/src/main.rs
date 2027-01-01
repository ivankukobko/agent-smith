//! `smith` — the agent-smith command line.

use std::io::{self, IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use smith_config::{ApprovalMode, CliOverrides, LoadOptions, LoadedConfig};

mod acp;
mod add_provider;
mod doctor;
mod edit_locks;
mod eval;
mod exec;
mod git_init;
mod gitdiff;
mod hardgit;
mod hosted;
mod models;
mod setup;
mod signin;
mod skills;
mod trust;
mod tui;
mod update;
mod web_search;
mod worktree;

#[derive(Debug, Parser)]
#[command(
    name = "smith",
    version,
    about = "A terminal coding agent for local and remote models"
)]
struct Cli {
    /// Model to use, as "<provider>/<model>" (overrides config and AGENT_SMITH_MODEL).
    #[arg(long, global = true)]
    model: Option<String>,

    /// Approval mode: read-only | ask | auto-edit | auto (overrides config and AGENT_SMITH_APPROVAL).
    #[arg(long, global = true, value_parser = parse_approval)]
    approval: Option<ApprovalMode>,

    /// Run as if started in this directory.
    #[arg(short = 'C', long = "cwd", global = true, value_name = "DIR")]
    cwd: Option<PathBuf>,

    /// Pick up this workspace's latest saved conversation (interactive UI).
    #[arg(short = 'c', long = "continue", conflicts_with = "resume")]
    continue_latest: bool,

    /// Pick up the saved conversation with this id (interactive UI; `/resume` lists them).
    #[arg(long, value_name = "ID")]
    resume: Option<String>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Inspect configuration.
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Trust (or with --revoke, untrust) this workspace's .agent-smith/config.toml, or set how much the agent may do
    /// here without asking (--level).
    Trust {
        #[arg(long, conflicts_with_all = ["level", "show"])]
        revoke: bool,
        /// Give this workspace a level in your config: `standard` (your usual settings), `relaxed` (runs sandboxed
        /// commands without asking, no network) or `open` (relaxed, with the network). It doesn't trust the
        /// project's config.
        #[arg(long, conflicts_with = "show")]
        level: Option<smith_config::TrustLevel>,
        /// Print this workspace's level and what it means.
        #[arg(long)]
        show: bool,
    },
    /// Run one task non-interactively and exit. Reads the prompt from stdin if none is given.
    ///
    /// Exit codes: 0 finished (with --goal: met), 1 error, 3 limit reached, 4 stuck (with --goal: no progress),
    /// 5 the goal is blocked on you, 130 cancelled.
    Exec {
        /// Print JSON lines (one event per line, then a final `result`) instead of text.
        #[arg(long)]
        json: bool,
        /// Treat the prompt as a goal: keep prompting the model until it's met (see /goal in the TUI).
        #[arg(long)]
        goal: bool,
        /// With --goal: the goal is met when this command succeeds (exit code 0). Runs in the sandbox after each
        /// round.
        #[arg(long, value_name = "COMMAND", requires = "goal")]
        until: Option<String>,
        prompt: Vec<String>,
    },
    /// Run the eval tasks (directories with a task.toml and files/) against the model and check each result.
    ///
    /// Each run works in a fresh temporary git repository, in auto mode unless the task says otherwise. Exits 1
    /// unless every run passed.
    Eval {
        /// Where the tasks are. Default: evals/ in the current directory.
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
        /// Runs per task, to see how often a model gets it right.
        #[arg(long, default_value_t = 1, value_name = "N")]
        repeat: u32,
        /// Print one JSON line per run, then a summary.
        #[arg(long)]
        json: bool,
        /// Keep each run's workspace and print where it is.
        #[arg(long)]
        keep: bool,
        /// Only these tasks.
        tasks: Vec<String>,
    },
    /// Replace this smith with the latest release (when the release installer put it here).
    ///
    /// The release's checksums must carry a signature by the project's release key, built into smith, and the
    /// download must match them; when the GitHub CLI (gh) is installed and signed in to github.com, the
    /// download's GitHub build attestation is checked too.
    Update {
        /// Only say whether there is a newer release.
        #[arg(long)]
        check: bool,
        /// Install this version (say, 0.5.0) instead of the latest.
        #[arg(long, value_name = "VERSION")]
        version: Option<String>,
        /// Install without checking the release's signature (for releases made before signing began). The
        /// GitHub build attestation, checked with gh, is then required.
        #[arg(long)]
        skip_signature: bool,
        /// Don't check the GitHub build attestation, even when gh is installed and signed in to github.com.
        #[arg(long)]
        skip_attestation: bool,
    },
    /// Serve the Agent Client Protocol (v1) on stdio, for editors such as Zed and Neovim.
    ///
    /// The editor starts this process and talks JSON-RPC over stdin/stdout. Each editor session loads config
    /// for its own directory.
    Acp,
    /// Show the audit log: the tool calls agents made in this workspace and what was decided.
    Audit {
        /// How many of the latest entries to show.
        #[arg(short = 'n', long, default_value_t = 40)]
        lines: usize,
        /// Print the raw JSON lines.
        #[arg(long)]
        json: bool,
    },
    /// Undo the agent's file changes from the latest prompt that changed files, restoring the files as they were
    /// before it. Run again to go further back. Changes you made to those files since are overwritten.
    Undo {
        /// List the checkpoints instead, newest first.
        #[arg(long)]
        list: bool,
    },
    /// Add skills: instructions the agent loads for a kind of task.
    Skills {
        #[command(subcommand)]
        command: SkillsCommand,
    },
    /// Show the sandbox commands run in here, or run a command line in it to see what it allows.
    Sandbox {
        #[command(subcommand)]
        command: Option<SandboxCommand>,
    },
    /// Check what a session needs: config, model and provider keys (contacting each provider), the sandbox,
    /// MCP server commands and the workspace. Exits 1 if anything is broken.
    Doctor {
        /// Don't contact the providers or local model servers.
        #[arg(long)]
        offline: bool,
    },
    /// Keep API keys in the OS keyring (macOS Keychain, Windows Credential Manager, the Secret Service on Linux),
    /// for `api_key = "keyring:NAME"` in config.
    Secret {
        #[command(subcommand)]
        command: SecretCommand,
    },
    /// Use OpenAI's models on your ChatGPT plan instead of an API key: signs in through the browser.
    Login {
        #[arg(default_value = "chatgpt")]
        service: signin::Service,
    },
    /// Sign out again: ends the sign-in at OpenAI and removes it from this machine.
    Logout {
        #[arg(default_value = "chatgpt")]
        service: signin::Service,
    },
    /// List the saved conversations of every workspace, or delete one.
    Sessions {
        #[command(subcommand)]
        command: SessionsCommand,
    },
    /// List the configured MCP servers and their tools, accept changed tool descriptions, sign in to remote ones.
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
}

#[derive(Debug, Subcommand)]
enum SessionsCommand {
    /// Saved conversations, newest first: id, age, prompts, title and workspace.
    List,
    /// Delete the saved conversation with this id, whichever workspace it's in. Can't be undone.
    Delete { id: String },
}

#[derive(Debug, Subcommand)]
enum McpCommand {
    /// Start each server (sandboxed) and show its tools, marking ones that changed since they were pinned.
    List,
    /// Accept a server's current tools and descriptions; changed ones are withheld until you do.
    Pin {
        /// The server's name in `mcp_servers`.
        server: String,
    },
    /// Sign in to a remote server with OAuth, in the browser.
    Login {
        /// The server's name in `mcp_servers`.
        server: String,
    },
    /// Forget the sign-in to a remote server.
    Logout {
        /// The server's name in `mcp_servers`.
        server: String,
    },
}

#[derive(Debug, Subcommand)]
enum SkillsCommand {
    /// Copy skills from a public git repository into your skills folder, after showing what is in them.
    Add {
        /// owner/repo on GitHub, the address of a folder on GitHub, or a repository's https:// address.
        source: String,
        /// Which skills, when there are several.
        names: Vec<String>,
        /// Install without asking.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
enum SecretCommand {
    /// Store a secret as NAME. It's read without echo from the terminal, or from stdin when that's a pipe
    /// (`op read op://vault/openai/key | smith secret set openai`). Replaces what was there.
    Set { name: String },
    /// Say whether NAME is stored (never prints the value).
    Check { name: String },
    /// Remove NAME from the keyring.
    Delete { name: String },
}

#[derive(Debug, Subcommand)]
enum SandboxCommand {
    /// Run a command line in the sandbox exactly as the shell tool would, without asking (you are running it).
    Run {
        /// The command line, e.g. `smith sandbox run -- cat ~/.ssh/id_ed25519`.
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Print the effective config, where each layer came from, and ignored project keys.
    Show,
    /// Print the JSON Schema for config.toml.
    Schema,
    /// Print the config file locations.
    Paths,
}

fn parse_approval(s: &str) -> Result<ApprovalMode, String> {
    s.parse()
}

fn main() -> ExitCode {
    // `smith __sandbox-exec …` (Linux): confine this process and become the command. Never returns then.
    smith_sandbox::run_helper_if_requested();
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            let _ = writeln!(io::stderr(), "error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    if let Some(Command::Update {
        check,
        version,
        skip_signature,
        skip_attestation,
    }) = cli.command
    {
        return update::run(update::Args {
            check,
            version,
            skip_signature,
            skip_attestation,
        });
    }
    let cwd = match cli.cwd {
        Some(dir) => dir,
        None => std::env::current_dir().context("cannot determine current directory")?,
    };
    let opts = LoadOptions::from_process(
        cwd,
        CliOverrides {
            model: cli.model,
            approval: cli.approval,
            search_url: None,
        },
    );
    // These two own stdout (the answer, or ACP frames), so they run before it's locked below.
    match cli.command {
        Some(Command::Exec {
            json,
            goal,
            until,
            prompt,
        }) => {
            let goal = goal.then_some(until);
            return exec::run(&opts, prompt, json, goal);
        }
        Some(Command::Acp) => return acp::run(&opts),
        Some(Command::Eval {
            dir,
            repeat,
            json,
            keep,
            tasks,
        }) => return eval::run(&opts, dir, tasks, repeat, json, keep),
        None => {
            let resume = match (cli.continue_latest, cli.resume) {
                (true, _) => tui::Resume::Latest,
                (false, Some(id)) => tui::Resume::Id(id),
                (false, None) => tui::Resume::No,
            };
            return tui::run(&opts, resume);
        }
        _ => {}
    }
    let mut out = io::stdout().lock();

    match cli.command {
        Some(Command::Config(ConfigCommand::Schema)) => {
            // Doesn't need a valid config, so it works even when the current one is broken.
            writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&smith_config::json_schema())?
            )?;
        }
        Some(Command::Config(ConfigCommand::Paths)) => {
            let show = |p: Option<PathBuf>| {
                p.map_or_else(|| "(none)".to_owned(), |p| p.display().to_string())
            };
            writeln!(out, "system:  {}", show(opts.system_file.clone()))?;
            writeln!(
                out,
                "user:    {}",
                show(
                    opts.user_dir
                        .as_ref()
                        .map(|d| d.join(smith_config::CONFIG_FILE))
                )
            )?;
            writeln!(
                out,
                "trust:   {}",
                show(
                    opts.user_dir
                        .as_ref()
                        .map(|d| d.join(smith_config::TRUST_FILE))
                )
            )?;
            let project = smith_config::find_project(&opts.cwd).map(|(_, file)| file);
            writeln!(out, "project: {}", show(project))?;
        }
        Some(Command::Config(ConfigCommand::Show)) => {
            let loaded = setup::load_config(&opts)?;
            show_config(&mut out, &loaded)?;
        }
        Some(Command::Trust {
            revoke,
            level,
            show,
        }) => match level {
            Some(level) => trust::set_level(&mut out, &opts, level)?,
            None if show => trust::show(&mut out, &opts)?,
            None => trust::trust(&mut out, &opts, revoke)?,
        },
        Some(Command::Undo { list }) => undo(&mut out, &opts, list)?,
        Some(Command::Audit { lines, json }) => audit(&mut out, &opts, lines, json)?,
        Some(Command::Sandbox { command }) => return sandbox(&mut out, &opts, command),
        Some(
            Command::Exec { .. } | Command::Acp | Command::Eval { .. } | Command::Update { .. },
        ) => {
            unreachable!("handled above")
        }
        Some(Command::Doctor { offline }) => return doctor::doctor(&mut out, &opts, offline),
        Some(Command::Mcp { command }) => mcp(&mut out, &opts, command)?,
        Some(Command::Secret { command }) => return secret(&mut out, command),
        Some(Command::Login { service }) => signin::login(&mut out, service)?,
        Some(Command::Logout { service }) => signin::logout(&mut out, service)?,
        Some(Command::Skills { command }) => {
            let SkillsCommand::Add { source, names, yes } = command;
            skills::add(&mut out, opts.user_dir.as_deref(), &source, &names, yes)?;
        }
        Some(Command::Sessions { command }) => return sessions(&mut out, command),
        None => unreachable!("handled above"),
    }
    Ok(ExitCode::SUCCESS)
}

fn sessions(out: &mut impl Write, command: SessionsCommand) -> Result<ExitCode> {
    let Some(state) = setup::state_dir() else {
        bail!("no state directory: set HOME or AGENT_SMITH_STATE_DIR");
    };
    match command {
        SessionsCommand::List => {
            let list = smith_core::SessionStore::list_everywhere(&state);
            if list.is_empty() {
                writeln!(
                    out,
                    "no saved conversations (in {})",
                    state.join("sessions").display()
                )?;
            }
            let now = smith_core::unix_now();
            for s in list {
                let title: String = s
                    .title
                    .replace(['\n', '\r'], " ")
                    .chars()
                    .take(50)
                    .collect();
                writeln!(
                    out,
                    "{}  {:>8}  {:>3} prompts  {title}  ({})",
                    s.id,
                    saved_age(now, s.updated),
                    s.prompts,
                    s.workspace.display()
                )?;
            }
        }
        SessionsCommand::Delete { id } => {
            match smith_core::SessionStore::delete_everywhere(&state, &id)
                .map_err(|e| anyhow!("{id}: {e}"))?
            {
                true => writeln!(out, "deleted {id}")?,
                false => {
                    writeln!(out, "no saved conversation {id}")?;
                    return Ok(ExitCode::FAILURE);
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// How long ago a conversation was saved, for a list.
fn saved_age(now: u64, then: u64) -> String {
    let secs = now.saturating_sub(then);
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

fn secret(out: &mut impl Write, command: SecretCommand) -> Result<ExitCode> {
    use smith_config::keyring;
    match command {
        SecretCommand::Set { name } => {
            let name = keyring_name(&name)?;
            let value = if io::stdin().is_terminal() {
                rpassword::prompt_password(format!("Value for keyring:{name} (not shown): "))?
            } else {
                let mut value = String::new();
                io::stdin().read_to_string(&mut value)?;
                value
            };
            let value = value.trim_end_matches(['\r', '\n']);
            if value.is_empty() {
                bail!("nothing to store: the value is empty");
            }
            keyring::set(name, value).map_err(|e| anyhow!("keyring:{name}: {e}"))?;
            writeln!(
                out,
                "stored keyring:{name} (service {}); use it as api_key = \"keyring:{name}\"",
                keyring::SERVICE
            )?;
        }
        SecretCommand::Check { name } => {
            let name = keyring_name(&name)?;
            match keyring::get(name).map_err(|e| anyhow!("keyring:{name}: {e}"))? {
                Some(_) => writeln!(out, "keyring:{name} is stored")?,
                None => {
                    writeln!(
                        out,
                        "keyring:{name} is not stored; add it with `smith secret set {name}`"
                    )?;
                    return Ok(ExitCode::FAILURE);
                }
            }
        }
        SecretCommand::Delete { name } => {
            let name = keyring_name(&name)?;
            if keyring::delete(name).map_err(|e| anyhow!("keyring:{name}: {e}"))? {
                writeln!(out, "removed keyring:{name}")?;
            } else {
                writeln!(out, "keyring:{name} wasn't stored")?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// NAME as given, or as the `keyring:NAME` it was copied from.
fn keyring_name(name: &str) -> Result<&str> {
    let name = name.strip_prefix("keyring:").unwrap_or(name).trim();
    if name.is_empty() {
        bail!("the name is empty");
    }
    Ok(name)
}

fn show_config(out: &mut impl Write, loaded: &LoadedConfig) -> Result<()> {
    writeln!(out, "# Layers (lowest precedence first):")?;
    for layer in &loaded.layers {
        let source = layer
            .source
            .as_ref()
            .map(|p| format!(" {}", p.display()))
            .unwrap_or_default();
        let note = layer
            .note
            .as_ref()
            .map(|n| format!(" ({n})"))
            .unwrap_or_default();
        writeln!(out, "#   {}{source}{note}", layer.kind.as_str())?;
    }
    if !loaded.ignored_project_keys.is_empty() {
        writeln!(
            out,
            "#\n# Ignored from the untrusted project config (run `smith trust` to apply):"
        )?;
        for key in &loaded.ignored_project_keys {
            writeln!(out, "#   {key}")?;
        }
    }
    if let Some(notice) = trust::user_only_notice(loaded) {
        writeln!(out, "#\n# {notice}")?;
    }
    writeln!(out, "\n{}", toml::to_string(&loaded.config)?)?;
    Ok(())
}

fn sandbox(
    out: &mut impl Write,
    opts: &LoadOptions,
    command: Option<SandboxCommand>,
) -> Result<ExitCode> {
    let config = setup::load_config(opts)?.config;
    let root = smith_core::find_workspace_root(&opts.cwd);
    let policy = smith_policy::Policy::new(&config, smith_policy::home_dir().as_deref())?;
    let workspace = std::sync::Arc::new(setup::open_workspace(&root, &policy)?);
    let (sandbox, notice) = setup::command_sandbox(&config, &workspace, &policy);
    let Some(sandbox) = sandbox else {
        let notice = notice.unwrap_or_else(|| "no sandbox".into());
        bail!("{}", notice.strip_prefix("warning: ").unwrap_or(&notice));
    };
    let Some(SandboxCommand::Run { command }) = command else {
        let spec = sandbox.spec();
        writeln!(out, "backend:   {}", sandbox.backend().describe())?;
        writeln!(out, "workspace: {}", workspace.root().display())?;
        writeln!(
            out,
            "network:   {}",
            if spec.network { "allowed" } else { "blocked" }
        )?;
        writeln!(out, "localhost: {}", setup::localhost_status(&sandbox))?;
        if spec.container {
            writeln!(
                out,
                "files:     whatever the container allows (no file rules of smith's own)"
            )?;
            return Ok(ExitCode::SUCCESS);
        }
        writeln!(out, "writable:")?;
        for p in &spec.writable {
            writeln!(out, "  {}", p.display())?;
        }
        writeln!(out, "no read or write:")?;
        for p in &spec.deny {
            writeln!(out, "  {p}")?;
        }
        if sandbox.backend() == smith_sandbox::Backend::MacosSeatbelt {
            writeln!(out, "no write:")?;
        } else {
            writeln!(out, "no write (changes are put back after each command):")?;
        }
        for p in &spec.protected {
            writeln!(out, "  {}", p.display())?;
        }
        return Ok(ExitCode::SUCCESS);
    };
    let shell = smith_tools::Shell::detect(Some(sandbox));
    let input = serde_json::json!({"command": command.join(" ")});
    let runtime = tokio::runtime::Runtime::new()?;
    let output = runtime
        .block_on(smith_tools::Tool::call(&shell, workspace, input))
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    writeln!(out, "{output}")?;
    Ok(ExitCode::SUCCESS)
}

fn mcp(out: &mut impl Write, opts: &LoadOptions, command: McpCommand) -> Result<()> {
    let config = setup::load_config(opts)?.config;
    let root = smith_core::find_workspace_root(&opts.cwd);
    let policy = smith_policy::Policy::new(&config, smith_policy::home_dir().as_deref())?;
    let workspace = setup::open_workspace(&root, &policy)?;
    let (sandbox, _) = setup::command_sandbox(&config, &workspace, &policy);
    let (servers, notices) = setup::mcp_servers(&config);
    for notice in notices {
        writeln!(out, "{notice}")?;
    }
    let servers: Vec<_> = match &command {
        McpCommand::List => servers,
        McpCommand::Pin { server }
        | McpCommand::Login { server }
        | McpCommand::Logout { server } => {
            let found: Vec<_> = servers.into_iter().filter(|s| &s.name == server).collect();
            if found.is_empty() {
                bail!("no enabled MCP server named {server:?} in mcp_servers");
            }
            found
        }
    };
    if let McpCommand::Login { .. } | McpCommand::Logout { .. } = &command {
        return mcp_login(
            out,
            &servers[0],
            matches!(command, McpCommand::Login { .. }),
        );
    }
    if servers.is_empty() {
        writeln!(
            out,
            "no MCP servers configured (add [mcp_servers.<name>] to config.toml)"
        )?;
        return Ok(());
    }
    let pins = setup::state_dir().map(|s| smith_mcp::PinStore::new(&s));
    let auth = setup::state_dir().map(|s| smith_mcp::AuthStore::new(&s));
    for server in &servers {
        let options = smith_mcp::StartOptions {
            cwd: workspace.root(),
            sandbox: sandbox.as_deref(),
            base_env: smith_tools::command_env(std::env::vars()),
            pins: None,
            auth: auth.as_ref(),
            timeout: smith_mcp::START_TIMEOUT,
        };
        let listed = smith_mcp::list_server(server, &options);
        let listed = match listed {
            Ok(x) => x,
            Err(smith_mcp::McpError::Unauthorized(why)) => {
                writeln!(
                    out,
                    "{}: needs you to sign in ({why}): run `smith mcp login {}`",
                    server.name, server.name
                )?;
                continue;
            }
            Err(e) => {
                writeln!(out, "{}: did not start: {e}", server.name)?;
                continue;
            }
        };
        match (&command, &pins) {
            (McpCommand::Pin { .. }, Some(pins)) => {
                pins.pin(server, &listed)?;
                writeln!(
                    out,
                    "{} ({}): pinned {} tool(s) and {} prompt(s)",
                    server.name,
                    listed.info,
                    listed.tools.len(),
                    listed.prompts.len()
                )?;
            }
            (McpCommand::Pin { .. }, None) => bail!("no state directory to keep pins in"),
            (McpCommand::Login { .. } | McpCommand::Logout { .. }, _) => {}
            (McpCommand::List, _) => {
                let status = match &pins {
                    Some(p) => p.status(server, &listed)?,
                    None => smith_mcp::PinStatus::default(),
                };
                let how = server.how(sandbox.is_some());
                writeln!(
                    out,
                    "{} ({}; {how}){}",
                    server.name,
                    listed.info,
                    if status.tools.is_none() {
                        " — not pinned yet"
                    } else {
                        ""
                    }
                )?;
                let mark = |status: &Option<Vec<bool>>, i: usize| match status {
                    Some(s) if !s[i] => "  [new or changed: withheld until `smith mcp pin`]",
                    _ => "",
                };
                let first = |description: &str| {
                    let line = description.lines().next().unwrap_or_default();
                    line.chars().take(160).collect::<String>()
                };
                for (i, def) in listed.tools.iter().enumerate() {
                    writeln!(
                        out,
                        "  {}{}\n      {}",
                        smith_mcp::qualified_name(&server.name, &def.name),
                        mark(&status.tools, i),
                        first(&def.description)
                    )?;
                }
                for (i, def) in listed.prompts.iter().enumerate() {
                    writeln!(
                        out,
                        "  /{} (a prompt){}\n      {}",
                        smith_mcp::prompt_command(&server.name, &def.name),
                        mark(&status.prompts, i),
                        first(&def.description)
                    )?;
                }
                if !listed.resources.is_empty() {
                    writeln!(
                        out,
                        "  {} resource(s), attached with @{}:<uri>",
                        listed.resources.len(),
                        server.name
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// `smith mcp login` / `logout`.
fn mcp_login(out: &mut impl Write, server: &smith_mcp::ServerConfig, login: bool) -> Result<()> {
    let Some(target) = server.oauth_target() else {
        bail!(
            "{} is a local server; sign-in is for remote (url) servers",
            server.name
        );
    };
    let Some(state) = setup::state_dir() else {
        bail!("no state directory to keep the sign-in in (set HOME or AGENT_SMITH_STATE_DIR)");
    };
    let store = smith_mcp::AuthStore::new(&state);
    if !login {
        let had = store.remove(&target)?;
        writeln!(
            out,
            "{}: {}",
            server.name,
            if had {
                "signed out"
            } else {
                "was not signed in"
            }
        )?;
        return Ok(());
    }
    let open = |url: &str| {
        eprintln!(
            "Opening your browser to sign in to {}. If it doesn't open, visit:\n\n  {url}\n",
            server.name
        );
        open_browser(url);
    };
    smith_mcp::login(&target, &store, &open, std::time::Duration::from_secs(300))
        .map_err(|e| anyhow::anyhow!("{}: {e}", server.name))?;
    writeln!(
        out,
        "{}: signed in; the tokens are in {}",
        server.name,
        store.path().display()
    )?;
    Ok(())
}

/// Opens `url` in the default browser, if there is one.
pub(crate) fn open_browser(url: &str) {
    let mut command = if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else if cfg!(windows) {
        // Not `cmd /c start`: cmd would treat the `&` in the URL as a command separator.
        let mut c = std::process::Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else {
        std::process::Command::new("xdg-open")
    };
    let _ = command
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

fn audit(out: &mut impl Write, opts: &LoadOptions, lines: usize, json: bool) -> Result<()> {
    let root = smith_core::find_workspace_root(&opts.cwd);
    let root = dunce::canonicalize(&root).unwrap_or(root);
    let Some(state) = setup::state_dir() else {
        bail!("no state directory: set HOME or AGENT_SMITH_STATE_DIR");
    };
    let path = smith_tools::AuditLog::path_for(&state, &root);
    let entries = smith_tools::AuditLog::tail(&path, lines)
        .with_context(|| format!("reading {}", path.display()))?;
    if entries.is_empty() {
        writeln!(
            out,
            "no tool calls recorded for {} (log: {})",
            root.display(),
            path.display()
        )?;
        return Ok(());
    }
    for entry in entries {
        if json {
            writeln!(out, "{}", serde_json::to_string(&entry)?)?;
        } else {
            writeln!(out, "{}", audit_line(&entry))?;
        }
    }
    Ok(())
}

/// One entry as `time  session  tool  what`.
fn audit_line(entry: &smith_tools::AuditEntry) -> String {
    use smith_tools::AuditEvent;
    let secs = entry.ts_unix_ms / 1000;
    let time = format!(
        "{:02}:{:02}:{:02}",
        (secs / 3600) % 24,
        (secs / 60) % 60,
        secs % 60
    );
    let what = match &entry.event {
        AuditEvent::Decision {
            input,
            decision,
            reason,
            approved,
            level,
        } => {
            let shown = input
                .get("command")
                .or_else(|| input.get("path"))
                .or_else(|| input.get("pattern"))
                .map_or_else(
                    || input.to_string(),
                    |v| v.as_str().map_or_else(|| v.to_string(), str::to_owned),
                );
            let decided = match (decision.as_str(), approved) {
                ("ask", Some(true)) => "approved".to_owned(),
                ("ask", Some(false)) => "rejected".to_owned(),
                (d, _) => d.to_owned(),
            };
            {
                let level = level
                    .as_ref()
                    .map(|l| format!(" [{l}]"))
                    .unwrap_or_default();
                format!("{decided:<8} {shown}  ({reason}){level}")
            }
        }
        AuditEvent::Result {
            ok,
            duration_ms,
            output_bytes,
            error,
        } => {
            let status = if *ok { "ok" } else { "failed" };
            let mut s = format!(
                "  -> {status} in {:.1}s, {output_bytes} bytes",
                *duration_ms as f64 / 1000.0
            );
            if let Some(e) = error {
                s.push_str(&format!(": {}", e.lines().next().unwrap_or_default()));
            }
            s
        }
    };
    format!(
        "{time} UTC  {:<14} {:<10} {what}",
        entry.session, entry.tool
    )
}

fn undo(out: &mut impl Write, opts: &LoadOptions, list: bool) -> Result<()> {
    let config = setup::load_config(opts)?.config;
    let root = smith_core::find_workspace_root(&opts.cwd);
    let policy = smith_policy::Policy::new(&config, smith_policy::home_dir().as_deref())?;
    let workspace = setup::open_workspace(&root, &policy)?;
    let Some(store) = workspace.checkpoints() else {
        bail!(
            "no state directory (set HOME or AGENT_SMITH_STATE_DIR), so there are no checkpoints"
        );
    };
    if list {
        let all = store.list();
        if all.is_empty() {
            writeln!(out, "No checkpoints for {}.", workspace.root().display())?;
        }
        for c in all {
            let state = if c.manifest.undone { " (undone)" } else { "" };
            writeln!(
                out,
                "{}{state}  {} file(s)  {}",
                c.id,
                c.manifest.files.len(),
                c.manifest.label.lines().next().unwrap_or("")
            )?;
            for f in &c.manifest.files {
                let how = if f.blob.is_some() {
                    "changed"
                } else {
                    "created"
                };
                writeln!(out, "    {how} {}", f.path)?;
            }
        }
        return Ok(());
    }
    let Some(undone) = store.undo_latest(&workspace)? else {
        writeln!(out, "Nothing to undo in {}.", workspace.root().display())?;
        return Ok(());
    };
    writeln!(
        out,
        "Undid the changes from: {}",
        undone.label.lines().next().unwrap_or("")
    )?;
    for path in &undone.restored {
        writeln!(out, "  restored {path}")?;
    }
    for path in &undone.removed {
        writeln!(out, "  deleted {path} (the agent had created it)")?;
    }
    Ok(())
}
