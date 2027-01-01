//! `smith doctor`: checks what a session needs, one line per finding, and says what to do about each problem.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Result;
use smith_config::{ApprovalMode, Config, LoadOptions, ProviderConfig, ProviderKind, SecretRef};

use crate::{models, setup};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Level {
    Ok,
    Info,
    Warn,
    Fail,
}

impl Level {
    fn mark(self) -> &'static str {
        match self {
            Level::Ok => "✓",
            Level::Info => "·",
            Level::Warn => "!",
            Level::Fail => "✗",
        }
    }
}

/// Findings, by section.
#[derive(Debug, Default)]
struct Report {
    sections: Vec<(&'static str, Vec<(Level, String)>)>,
}

impl Report {
    fn section(&mut self, title: &'static str) -> &mut Vec<(Level, String)> {
        self.sections.push((title, Vec::new()));
        &mut self.sections.last_mut().expect("just pushed").1
    }

    fn count(&self, level: Level) -> usize {
        self.sections
            .iter()
            .flat_map(|(_, f)| f)
            .filter(|(l, _)| *l == level)
            .count()
    }

    fn print(&self, out: &mut impl Write) -> std::io::Result<()> {
        for (title, findings) in &self.sections {
            writeln!(out, "\n{title}")?;
            for (level, text) in findings {
                writeln!(out, "  {} {text}", level.mark())?;
            }
        }
        let (fails, warns) = (self.count(Level::Fail), self.count(Level::Warn));
        writeln!(
            out,
            "\n{}",
            match (fails, warns) {
                (0, 0) => "Everything looks fine.".to_owned(),
                (0, w) => format!("No problems, {w} {}.", plural(w, "warning")),
                (f, w) => format!(
                    "{f} {}, {w} {}.",
                    plural(f, "problem"),
                    plural(w, "warning")
                ),
            }
        )
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        word.to_owned()
    } else {
        format!("{word}s")
    }
}

pub(crate) fn doctor(out: &mut impl Write, opts: &LoadOptions, offline: bool) -> Result<ExitCode> {
    writeln!(
        out,
        "smith {} · {} {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    )?;
    let mut report = Report::default();

    let config_section = report.section("Config");
    let loaded = match crate::setup::load_config(opts) {
        Ok(loaded) => loaded,
        Err(e) => {
            config_section.push((Level::Fail, format!("the config doesn't load: {e:#}")));
            report.print(out)?;
            return Ok(ExitCode::FAILURE);
        }
    };
    for layer in &loaded.layers {
        if let Some(source) = &layer.source {
            let note = layer
                .note
                .as_deref()
                .map(|n| format!(" ({n})"))
                .unwrap_or_default();
            config_section.push((
                Level::Ok,
                format!("{}: {}{note}", layer.kind.as_str(), source.display()),
            ));
        }
    }
    if let Some(project) = &loaded.project
        && !loaded.ignored_project_keys.is_empty()
    {
        config_section.push((
            Level::Warn,
            format!(
                "{} is untrusted, so these settings are ignored: {}; review it, then `smith trust`",
                project.file.display(),
                loaded.ignored_project_keys.join(", ")
            ),
        ));
    }
    if let Some(notice) = crate::trust::user_only_notice(&loaded) {
        config_section.push((Level::Warn, notice));
    }
    let config = &loaded.config;
    check_levels(config_section, config, opts.home.as_deref());

    let runtime = tokio::runtime::Runtime::new()?;
    let model_section = report.section("Model");
    runtime.block_on(check_model(model_section, config, offline));

    let providers = report.section("Providers");
    let default_provider = config
        .default_model
        .as_deref()
        .and_then(|m| m.split_once('/'))
        .map(|(p, _)| p.to_owned());
    if config.providers.is_empty() {
        providers.push((
            Level::Fail,
            "none configured; run `smith` to set one up".into(),
        ));
    }
    for (name, provider) in &config.providers {
        let is_default = default_provider.as_deref() == Some(name.as_str());
        runtime.block_on(check_provider(
            providers, name, provider, is_default, offline,
        ));
    }

    let root = smith_core::find_workspace_root(&opts.cwd);
    check_sandbox(report.section("Sandbox"), config, &root);
    check_mcp(report.section("MCP servers"), config);
    let search = report.section("Web search");
    search.push(match crate::web_search::tool(&config.web_search) {
        Ok(Some(tool)) => (Level::Ok, format!("searches go to {}", tool.host())),
        Ok(None) => (Level::Info, "none configured".into()),
        Err(why) => (Level::Fail, why),
    });
    check_workspace(report.section("Workspace"), &root);
    check_updates(report.section("Updates"), offline);

    report.print(out)?;
    Ok(if report.count(Level::Fail) > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

async fn check_model(findings: &mut Vec<(Level, String)>, config: &Config, offline: bool) {
    let Some(id) = config.default_model.as_deref() else {
        findings.push((
            Level::Fail,
            "no default_model; run `smith` to pick one".into(),
        ));
        return;
    };
    let Some((provider_name, model)) = id.split_once('/') else {
        findings.push((
            Level::Fail,
            format!("default_model {id:?} isn't <provider>/<model>"),
        ));
        return;
    };
    let Some(provider) = config.providers.get(provider_name) else {
        findings.push((
            Level::Fail,
            format!("default_model {id}: provider {provider_name:?} isn't configured"),
        ));
        return;
    };
    findings.push((Level::Ok, format!("default model {id}")));
    for (role, id) in config.models.set() {
        findings.push((Level::Ok, format!("model for {role}: {id}")));
    }
    for notice in models::role_notices(config, id) {
        findings.push((Level::Info, notice));
    }
    let info = provider.models.get(model);
    let configured = info.and_then(|m| m.context_window);
    match info.and_then(|m| m.supports_tools) {
        Some(false) => findings.push((
            Level::Info,
            "tool calls: text protocol (supports_tools = false)".into(),
        )),
        None if provider.kind == ProviderKind::OpenaiCompatible => findings.push((
            Level::Info,
            "tool calls: native, switching to the text protocol if the server refuses tools".into(),
        )),
        _ => {}
    }
    if offline {
        return;
    }
    match models::server_status(config, id).await {
        None => {}
        Some(Err(e)) => findings.push((
            Level::Fail,
            format!("the local server for {id} doesn't answer: {e}"),
        )),
        Some(Ok(server)) => {
            match server.models.iter().find(|m| models::same_model(&m.id, model)) {
                None => findings.push((
                    Level::Warn,
                    format!(
                        "{} at {} hasn't loaded {model}; it loads on the first prompt if the server allows it",
                        server.kind, server.url
                    ),
                )),
                Some(loaded) => match (loaded.context, configured) {
                    (Some(have), Some(want)) if have != want => findings.push((
                        Level::Warn,
                        format!(
                            "{} has {model} loaded with a {have} token context, but context_window is {want}; \
                             smith uses {have} (`/reload` in the terminal UI loads it again with {want})",
                            server.kind
                        ),
                    )),
                    (Some(have), _) => findings.push((
                        Level::Ok,
                        format!("{} has {model} loaded with a {have} token context", server.kind),
                    )),
                    (None, _) => findings.push((
                        Level::Ok,
                        format!("{} has {model} loaded", server.kind),
                    )),
                },
            }
        }
    }
}

async fn check_provider(
    findings: &mut Vec<(Level, String)>,
    name: &str,
    provider: &ProviderConfig,
    is_default: bool,
    offline: bool,
) {
    // A problem with a provider the default model doesn't use is only a warning.
    let bad = if is_default { Level::Fail } else { Level::Warn };
    if provider.uses_chatgpt() {
        findings.push(check_chatgpt(name, is_default, offline).await);
        return;
    }
    let Some(base) = provider
        .base_url
        .as_deref()
        .or_else(|| smith_providers::default_base_url(provider.kind))
        .map(|b| b.trim_end_matches('/').to_owned())
    else {
        findings.push((bad, format!("{name}: needs base_url")));
        return;
    };
    if provider.needs_key() && provider.api_key.is_none() && provider.api_key_command.is_empty() {
        findings.push((
            bad,
            format!("{name}: needs api_key, e.g. \"${{env:...}}\" or \"keyring:{name}\""),
        ));
        return;
    }
    if let Some(Err(e)) = provider.api_key.as_ref().map(SecretRef::resolve) {
        findings.push((bad, format!("{name}: api_key: {e}")));
        return;
    }
    let key_note = match (&provider.api_key, provider.api_key_command.first()) {
        (Some(reference), _) => format!(", key from {}", describe_ref(reference)),
        (None, Some(program)) => format!(", key from {program}"),
        (None, None) => String::new(),
    };
    let has_key = !key_note.is_empty();
    if offline {
        findings.push((
            Level::Ok,
            format!("{name}: {base}{key_note} (not contacted: --offline)"),
        ));
        return;
    }
    let headers = match smith_providers::credentials(name, provider, SecretRef::resolve).await {
        Ok(headers) => headers,
        Err(e) => {
            findings.push((bad, format!("{name}: {e}")));
            return;
        }
    };
    if provider.kind == ProviderKind::Vertex {
        findings.push((
            Level::Ok,
            format!(
                "{name}: {base}{key_note} (not contacted: Vertex has no list of models to ask for)"
            ),
        ));
        return;
    }
    let local = models::is_loopback(&base);
    let mut client = reqwest::Client::builder()
        .timeout(Duration::from_secs(if local { 3 } else { 10 }))
        .redirect(reqwest::redirect::Policy::none());
    if local {
        client = client.no_proxy();
    }
    let Ok(client) = client.build() else {
        findings.push((Level::Warn, format!("{name}: couldn't make an HTTP client")));
        return;
    };
    let url = match provider.kind {
        ProviderKind::Anthropic => format!("{base}/v1/models"),
        _ => format!("{base}/models"),
    };
    let mut request = client.get(&url);
    if provider.kind == ProviderKind::Anthropic {
        request = request.header("anthropic-version", "2023-06-01");
    }
    let request = request.headers(headers);
    let response = match request.send().await {
        Ok(response) => response,
        Err(e) if e.is_connect() && local && !is_default => {
            findings.push((
                Level::Info,
                format!("{name}: {base} isn't running (the default model doesn't use it)"),
            ));
            return;
        }
        Err(e) => {
            let why = if e.is_timeout() {
                "timed out".to_owned()
            } else if e.is_connect() {
                "can't connect (is it running?)".to_owned()
            } else {
                e.to_string()
            };
            findings.push((bad, format!("{name}: {url}: {why}")));
            return;
        }
    };
    let (level, text) = http_finding(response.status().as_u16(), has_key);
    findings.push((
        if level == Level::Fail { bad } else { level },
        format!("{name}: {base}{key_note}: {text}"),
    ));
}

async fn check_chatgpt(name: &str, is_default: bool, offline: bool) -> (Level, String) {
    let bad = if is_default { Level::Fail } else { Level::Warn };
    let client = match crate::signin::client_for_requests() {
        Ok(client) => client,
        Err(e) if is_default => return (bad, format!("{name}: {e:#}")),
        Err(e) => return (Level::Info, format!("{name}: {e:#}")),
    };
    match client.account() {
        Err(e) => return (bad, format!("{name}: {e}")),
        Ok(None) => {
            let level = if is_default { Level::Fail } else { Level::Info };
            return (
                level,
                format!("{name}: not signed in; `smith login chatgpt` uses your ChatGPT plan"),
            );
        }
        Ok(Some(_)) if offline => {
            return (
                Level::Ok,
                format!("{name}: signed in with ChatGPT (not contacted: --offline)"),
            );
        }
        Ok(Some(_)) => {}
    }
    match client.models().await {
        Ok(models) => (
            Level::Ok,
            format!(
                "{name}: signed in with ChatGPT, {} model(s) on your plan",
                models.len()
            ),
        ),
        Err(e) => (bad, format!("{name}: {e}")),
    }
}

/// What a provider's answer to `GET …/models` says about it.
pub(crate) fn http_finding(status: u16, has_key: bool) -> (Level, String) {
    match status {
        200..=299 if has_key => (Level::Ok, "reachable, key accepted".into()),
        200..=299 => (Level::Ok, "reachable".into()),
        401 | 403 if has_key => (Level::Fail, format!("the key was refused (HTTP {status})")),
        401 | 403 => (
            Level::Fail,
            format!("needs a key (HTTP {status}); set api_key"),
        ),
        404 => (
            Level::Warn,
            "reachable, but it has no model list here (HTTP 404); check base_url".into(),
        ),
        _ => (Level::Warn, format!("answered HTTP {status}")),
    }
}

fn describe_ref(reference: &SecretRef) -> String {
    match reference {
        SecretRef::Env(name) => format!("${name}"),
        SecretRef::Keyring(name) => format!("the OS keyring ({name})"),
    }
}

fn check_sandbox(findings: &mut Vec<(Level, String)>, config: &Config, root: &Path) {
    let built = smith_policy::Policy::new(config, smith_policy::home_dir().as_deref())
        .map_err(anyhow::Error::from)
        .and_then(|policy| {
            let workspace = std::sync::Arc::new(setup::open_workspace(root, &policy)?);
            Ok(setup::command_sandbox(config, &workspace, &policy))
        });
    let (sandbox, notice) = match built {
        Ok(built) => built,
        Err(e) => {
            findings.push((Level::Fail, format!("can't set up the workspace: {e:#}")));
            return;
        }
    };
    let Some(sandbox) = sandbox else {
        let why = notice.unwrap_or_else(|| "no sandbox".into());
        let why = why.strip_prefix("warning: ").unwrap_or(&why).to_owned();
        let level = if config.approval == ApprovalMode::Auto {
            Level::Warn
        } else {
            Level::Info
        };
        findings.push((level, why));
        if !config.policy.commands.allow.is_empty() {
            findings.push((
                Level::Warn,
                format!(
                    "{} command allow {} here, so matching commands run without asking and without a sandbox; \
                     keep them to read-only commands",
                    config.policy.commands.allow.len(),
                    if config.policy.commands.allow.len() == 1 { "rule applies" } else { "rules apply" }
                ),
            ));
        }
        return;
    };
    let network = if sandbox.spec().network {
        "network allowed"
    } else {
        "no network"
    };
    findings.push((
        Level::Ok,
        format!("{}, {network}", sandbox.backend().describe()),
    ));
    if !sandbox.spec().network {
        findings.push((
            Level::Info,
            format!("localhost: {}", crate::setup::localhost_status(&sandbox)),
        ));
    }
    // Run something in it, the way the shell tool does.
    let shell = Path::new("/bin/sh");
    let (program, args) = sandbox.wrap(shell, &["-c".into(), "exit 0".into()]);
    let ran = std::process::Command::new(&program)
        .args(&args)
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output();
    match ran {
        Ok(o) if o.status.success() => {
            findings.push((Level::Ok, "a sandboxed command ran".into()));
        }
        Ok(o) => findings.push((
            Level::Fail,
            format!(
                "a sandboxed command failed: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            ),
        )),
        Err(e) => findings.push((
            Level::Fail,
            format!("can't start the sandbox ({}): {e}", program.display()),
        )),
    }
    findings.push((
        Level::Info,
        format!(
            "approval: {}{}",
            config.approval,
            if config.approval == ApprovalMode::Auto {
                " (commands run sandboxed without asking)"
            } else {
                ""
            }
        ),
    ));
}

fn check_mcp(findings: &mut Vec<(Level, String)>, config: &Config) {
    let (_, notices) = setup::mcp_servers(config);
    for notice in notices {
        findings.push((Level::Warn, notice));
    }
    if config.mcp_servers.is_empty() {
        findings.push((Level::Info, "none configured".into()));
    }
    for (name, server) in &config.mcp_servers {
        if !server.enabled {
            findings.push((Level::Info, format!("{name}: disabled")));
        } else if let Some(command) = &server.command {
            match find_program(command) {
                Some(path) => findings.push((
                    Level::Ok,
                    format!("{name}: `{command}` is {}", path.display()),
                )),
                None => findings.push((
                    Level::Fail,
                    format!("{name}: `{command}` isn't installed or isn't on PATH"),
                )),
            }
        } else if let Some(url) = &server.url {
            findings.push((
                Level::Info,
                format!("{name}: {url} (`smith mcp list` connects and shows its tools)"),
            ));
        }
    }
}

/// `program` as an existing file: a path, or found on PATH.
pub(crate) fn find_program(program: &str) -> Option<PathBuf> {
    let path = Path::new(program);
    if path.components().count() > 1 {
        return path.is_file().then(|| path.to_owned());
    }
    let candidates: Vec<String> = if cfg!(windows) {
        ["", ".exe", ".cmd", ".bat"]
            .iter()
            .map(|ext| format!("{program}{ext}"))
            .collect()
    } else {
        vec![program.to_owned()]
    };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .flat_map(|dir| candidates.iter().map(move |c| dir.join(c)))
        .find(|p| p.is_file())
}

/// Whether `smith update` can work here: it checks each release's signature with a key built into smith, and its
/// GitHub build attestation too when gh is installed and signed in to github.com.
fn check_updates(findings: &mut Vec<(Level, String)>, offline: bool) {
    if !crate::update::installed_by_installer() {
        findings.push((
            Level::Info,
            "smith update leaves this smith alone: the release installer didn't put it here".into(),
        ));
        return;
    }
    match crate::update::release_keys() {
        Ok(keys) if keys.is_empty() => findings.push((
            Level::Warn,
            "this smith has no key to check release signatures with, so smith update installs a release only \
             with --skip-signature: install the latest release with the installer (see the README)"
                .into(),
        )),
        Ok(_) => findings.push((
            Level::Ok,
            "smith update checks each release's signature with the key built into smith".into(),
        )),
        Err(e) => findings.push((Level::Fail, format!("{e:#}"))),
    }
    // gh only adds a check, so its absence is information, not a problem.
    match crate::update::gh_unready(!offline) {
        None if offline => findings.push((
            Level::Info,
            "the GitHub CLI (gh) is installed: smith update also checks each release's build attestation when \
             gh is signed in to github.com (not checked: --offline)"
                .into(),
        )),
        None => findings.push((
            Level::Info,
            "smith update also checks each release's GitHub build attestation with gh".into(),
        )),
        Some(why) => findings.push((
            Level::Info,
            format!("{why}, so smith update checks only the signature, not the GitHub build attestation"),
        )),
    }
}

/// The workspaces with a level, so one given long ago isn't forgotten.
fn check_levels(findings: &mut Vec<(Level, String)>, config: &Config, home: Option<&Path>) {
    for (key, entry) in &config.workspaces {
        if entry.level == smith_config::TrustLevel::Standard {
            continue;
        }
        let gone = smith_config::workspace_key_path(key, home).is_none();
        let (level, note) = if gone {
            (
                Level::Warn,
                "; that folder isn't there now, and whatever is put there next gets this level",
            )
        } else {
            (Level::Info, "")
        };
        findings.push((
            level,
            format!("{key} is {}: {}{note}", entry.level, entry.level.describe()),
        ));
    }
}

fn check_workspace(findings: &mut Vec<(Level, String)>, root: &Path) {
    findings.push((Level::Ok, format!("{}", root.display())));
    let instructions = smith_core::INSTRUCTION_FILES
        .into_iter()
        .find(|name| root.join(name).is_file());
    findings.push(match instructions {
        Some(name) => (Level::Ok, format!("{name} found (project instructions)")),
        None => (
            Level::Info,
            "no AGENTS.md (optional: project instructions for the agent)".into(),
        ),
    });
    match setup::state_dir() {
        Some(dir) => findings.push((
            Level::Ok,
            format!("checkpoints, sessions and the audit log go under {}", dir.display()),
        )),
        None => findings.push((
            Level::Warn,
            "no state directory (set HOME or AGENT_SMITH_STATE_DIR): no undo, saved sessions or audit log".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_answers_become_findings() {
        assert_eq!(http_finding(200, true).0, Level::Ok);
        assert_eq!(
            http_finding(401, true),
            (Level::Fail, "the key was refused (HTTP 401)".into())
        );
        assert!(http_finding(401, false).1.contains("needs a key"));
        assert_eq!(http_finding(404, false).0, Level::Warn);
        assert_eq!(http_finding(500, true).0, Level::Warn);
    }

    #[test]
    fn programs_are_found_on_path_or_by_path() {
        let exe = std::env::current_exe().expect("exe");
        assert_eq!(find_program(&exe.display().to_string()), Some(exe));
        assert!(find_program("surely-not-a-real-program-6b1f").is_none());
        #[cfg(unix)]
        assert!(find_program("sh").is_some());
    }

    #[test]
    fn the_summary_counts_problems_and_warnings() {
        let mut r = Report::default();
        r.section("A").push((Level::Fail, "x".into()));
        r.section("B")
            .extend([(Level::Warn, "y".into()), (Level::Ok, "z".into())]);
        let mut out = Vec::new();
        r.print(&mut out).expect("print");
        let out = String::from_utf8(out).expect("utf8");
        assert!(out.contains("\nA\n  ✗ x\n"), "{out}");
        assert!(out.ends_with("1 problem, 1 warning.\n"), "{out}");
    }
}
