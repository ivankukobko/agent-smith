//! `/provider add`: asks for what a model provider needs, checks it where that is possible, shows what it will
//! write, and saves it. The key goes in the OS keyring or comes from a program; the config only names it.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use serde_json::Value;
use smith_config::{
    AuthHeader, Config, ProviderConfig, ProviderKind, Secret, SecretError, SecretRef,
};
use smith_tui::{Choice, Dialogs, Picker, SecretInput};

use crate::hosted::{self, Hosted};
use crate::models::{self, ANTHROPIC_MODELS};

/// How long listing a provider's models may take.
const LIST_TIMEOUT: Duration = Duration::from_secs(10);

/// Where keys are kept: the OS keyring, or something else in tests.
pub(crate) trait Keys {
    fn has(&self, name: &str) -> bool;
    fn store(&self, name: &str, key: &str) -> Result<(), String>;
}

pub(crate) struct Keyring;

impl Keys for Keyring {
    fn has(&self, name: &str) -> bool {
        matches!(smith_config::keyring::get(name), Ok(Some(_)))
    }
    fn store(&self, name: &str, key: &str) -> Result<(), String> {
        smith_config::keyring::set(name, key)
    }
}

/// What was added.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Added {
    pub name: String,
    pub config: ProviderConfig,
    pub model: String,
}

impl Added {
    pub(crate) fn id(&self) -> String {
        format!("{}/{}", self.name, self.model)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Service {
    Hosted(Hosted),
    Bedrock,
    Vertex,
    Foundry,
    AzureOpenai,
    /// A company's gateway, or any server that speaks Anthropic's API.
    AnthropicApi,
    OpenaiApi,
}

impl Service {
    fn all(config: &Config) -> Vec<Self> {
        let hosted = Hosted::ALL
            .into_iter()
            .filter(|h| !config.providers.contains_key(h.name()))
            .map(Service::Hosted);
        hosted
            .chain([
                Service::Bedrock,
                Service::Vertex,
                Service::Foundry,
                Service::AzureOpenai,
                Service::AnthropicApi,
                Service::OpenaiApi,
            ])
            .collect()
    }

    fn label(self) -> String {
        match self {
            Service::Hosted(h) => h.label().to_owned(),
            Service::Bedrock => "Claude on Amazon Bedrock".into(),
            Service::Vertex => "Claude on Google Cloud (Vertex AI)".into(),
            Service::Foundry => "Claude in Microsoft Foundry".into(),
            Service::AzureOpenai => "Azure OpenAI".into(),
            Service::AnthropicApi => "Another server with Anthropic's API".into(),
            Service::OpenaiApi => "Another server with OpenAI's API".into(),
        }
    }

    fn detail(self) -> &'static str {
        match self {
            Service::Hosted(_) => "an API key",
            Service::Bedrock => "a Bedrock API key",
            Service::Vertex => "gcloud's sign-in",
            Service::Foundry => "an API key or the Azure CLI's sign-in",
            Service::AzureOpenai => "an API key or the Azure CLI's sign-in",
            Service::AnthropicApi => "a company gateway, a proxy",
            Service::OpenaiApi => "a company gateway, OpenRouter, vLLM, …",
        }
    }
}

/// Goes back to the list of services when a question is cancelled.
macro_rules! or_back {
    ($answer:expr) => {
        match $answer {
            Some(value) => value,
            None => return Ok(None),
        }
    };
}

/// Adds a provider to the config file at `path`. `None`: the user changed their mind.
pub(crate) async fn add(
    ui: &mut dyn Dialogs,
    config: &Config,
    path: &Path,
    keys: &dyn Keys,
) -> Result<Option<Added>> {
    loop {
        let services = Service::all(config);
        let choices = services
            .iter()
            .map(|s| Choice::new(s.label(), s.detail()))
            .collect();
        let picker = Picker::new(
            "Add a provider",
            "Whose models do you want to use?",
            choices,
        );
        let Some(index) = ui.pick(picker).await? else {
            return Ok(None);
        };
        if let Some(added) = set_up(ui, config, path, keys, services[index]).await? {
            return Ok(Some(added));
        }
    }
}

async fn set_up(
    ui: &mut dyn Dialogs,
    config: &Config,
    path: &Path,
    keys: &dyn Keys,
    service: Service,
) -> Result<Option<Added>> {
    let (mut name, mut provider) = or_back!(address(ui, service).await?);
    if matches!(service, Service::AnthropicApi | Service::OpenaiApi) {
        let taken = |n: &str| config.providers.contains_key(n);
        let body = "A short name for it: its models are then <name>/<model>.";
        name = or_back!(
            ask(ui, "Name", body, &unused(&name, config), |n| {
                if !n
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
                {
                    Err("Use lower-case letters, digits, - and _ only.".into())
                } else if taken(n) {
                    Err(format!("There is a provider called {n} already."))
                } else {
                    Ok(n.to_owned())
                }
            })
            .await?
        );
    } else {
        name = unused(&name, config);
    }

    let mut pasted = None;
    let listed = loop {
        pasted = or_back!(key(ui, service, &name, &mut provider, pasted).await?);
        ui.message(&format!("Checking {}…", service.label()))?;
        let problem = match list(service, &name, &provider, pasted.as_deref()).await {
            Ok(listed) => break listed,
            Err(problem) => problem,
        };
        let picker = Picker::new(
            "That didn't work",
            problem,
            vec![Choice::new("Try again", ""), Choice::new("Back", "")],
        );
        if ui.pick(picker).await? != Some(0) {
            return Ok(None);
        }
    };
    let model = or_back!(model(ui, service, &listed).await?);
    // `/model` lists the models of the providers' own APIs and Claude's; others it knows from the config.
    let known = ANTHROPIC_MODELS
        .iter()
        .any(|(m, _)| model.strip_prefix("anthropic.").unwrap_or(&model) == *m);
    if provider.base_url.is_some() && !(known && speaks_claude(provider.kind)) {
        provider.models.insert(model.clone(), Default::default());
    }
    let added = Added {
        name,
        config: provider,
        model,
    };
    Ok(save(ui, path, keys, &added, pasted.as_deref())
        .await?
        .then_some(added))
}

fn speaks_claude(kind: ProviderKind) -> bool {
    matches!(kind, ProviderKind::Anthropic | ProviderKind::Vertex)
}

/// `name`, or with a number when there is one already.
fn unused(name: &str, config: &Config) -> String {
    let taken = |n: &str| config.providers.contains_key(n);
    if !taken(name) {
        return name.to_owned();
    }
    (2..)
        .map(|n| format!("{name}-{n}"))
        .find(|n| !taken(n))
        .unwrap_or_default()
}

/// Asks for a line of text until `check` takes it.
async fn ask<T>(
    ui: &mut dyn Dialogs,
    title: &str,
    body: &str,
    start: &str,
    check: impl Fn(&str) -> Result<T, String>,
) -> Result<Option<T>> {
    let mut text = start.to_owned();
    let mut problem = String::new();
    loop {
        let input = SecretInput::new(title, format!("{body}{problem}")).shown(&text);
        text = or_back!(ui.ask(input).await?);
        match check(&text) {
            Ok(value) => return Ok(Some(value)),
            Err(why) => problem = format!("\n\n{why}"),
        }
    }
}

/// One part of a host name or path: nothing that could lead the address elsewhere.
fn part(text: &str) -> Result<String, String> {
    let fine = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    if text.bytes().all(fine) && !text.starts_with('-') {
        Ok(text.to_owned())
    } else {
        Err("Use letters, digits and - only.".into())
    }
}

/// The provider's address, and a name for it.
async fn address(
    ui: &mut dyn Dialogs,
    service: Service,
) -> Result<Option<(String, ProviderConfig)>> {
    let at = |name: &str, kind, url: String| {
        let config = ProviderConfig {
            base_url: Some(url),
            ..ProviderConfig::new(kind)
        };
        Ok(Some((name.to_owned(), config)))
    };
    let title = service.label();
    match service {
        Service::Hosted(h) => Ok(Some((h.name().to_owned(), ProviderConfig::new(h.kind())))),
        Service::Bedrock => {
            let body = "The AWS region to use, where your account has access to Claude.";
            let region = or_back!(ask(ui, &title, body, "us-east-1", part).await?);
            let url = format!("https://bedrock-mantle.{region}.api.aws/anthropic");
            at("bedrock", ProviderKind::Anthropic, url)
        }
        Service::Vertex => {
            let body = "The id of your Google Cloud project.";
            let project = or_back!(
                ask(ui, &title, body, "", |p| {
                    // Older projects are `example.com:name`.
                    let fine = |b: u8| b.is_ascii_alphanumeric() || b"-.:".contains(&b);
                    if p.bytes().all(fine) && !p.starts_with('.') {
                        Ok(p.to_owned())
                    } else {
                        Err("That isn't a project id.".into())
                    }
                })
                .await?
            );
            let body = "The location: global, us, eu, or a region such as us-east5. Newer models need one of the \
                        first three.";
            let location = or_back!(ask(ui, &title, body, "global", part).await?);
            at(
                "vertex",
                ProviderKind::Vertex,
                vertex_url(&project, &location),
            )
        }
        Service::Foundry => {
            let body = "The name of your Foundry resource: the first part of its address, \
                        https://<name>.services.ai.azure.com.";
            let resource = or_back!(ask(ui, &title, body, "", part).await?);
            let url = format!("https://{resource}.services.ai.azure.com/anthropic");
            at("foundry", ProviderKind::Anthropic, url)
        }
        Service::AzureOpenai => {
            let body = "The name of your Azure OpenAI resource: the first part of its address, \
                        https://<name>.openai.azure.com.";
            let resource = or_back!(ask(ui, &title, body, "", part).await?);
            let url = format!("https://{resource}.openai.azure.com/openai/v1");
            at("azure", ProviderKind::Openai, url)
        }
        Service::AnthropicApi | Service::OpenaiApi => {
            let claude = service == Service::AnthropicApi;
            let body = if claude {
                "The server's address, without /v1/messages at the end."
            } else {
                "The server's address, up to the part before /chat/completions: it often ends in /v1."
            };
            let (url, name) = or_back!(
                ask(ui, &title, body, "https://", |text| server_url(
                    text, claude
                ))
                .await?
            );
            let kind = if claude {
                ProviderKind::Anthropic
            } else {
                ProviderKind::OpenaiCompatible
            };
            at(&name, kind, url)
        }
    }
}

fn vertex_url(project: &str, location: &str) -> String {
    let host = match location {
        "global" => "aiplatform.googleapis.com".to_owned(),
        "us" | "eu" => format!("aiplatform.{location}.rep.googleapis.com"),
        region => format!("{region}-aiplatform.googleapis.com"),
    };
    format!("https://{host}/v1/projects/{project}/locations/{location}")
}

/// A server's address and a name made from it.
fn server_url(text: &str, needs_key: bool) -> Result<(String, String), String> {
    let text = text.trim_end_matches('/');
    let url = reqwest::Url::parse(text).map_err(|e| format!("That isn't an address ({e})."))?;
    let host = url.host_str().unwrap_or_default();
    if !matches!(url.scheme(), "http" | "https") || host.is_empty() {
        return Err("Start with https://, or http:// for a server on this machine.".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Leave the user name and password out: the key comes next.".into());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("Leave out everything from ? or # on.".into());
    }
    if needs_key && sends_openly(text) {
        return Err("Use https://: anyone on the way could read the key otherwise.".into());
    }
    let name = match url.host() {
        Some(url::Host::Domain(host)) if host != "localhost" => {
            let parts: Vec<&str> = host.split('.').collect();
            let main = parts.len().checked_sub(2).and_then(|i| parts.get(i));
            main.unwrap_or(&"server").to_string()
        }
        _ => "server".to_owned(),
    };
    Ok((text.to_owned(), name))
}

/// Whether what is sent to `url` can be read on the way.
fn sends_openly(url: &str) -> bool {
    url.to_ascii_lowercase().starts_with("http:") && !models::is_loopback(url)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum KeyWay {
    Paste,
    Env,
    /// This program.
    Run(&'static [&'static str]),
    Program,
    None,
}

const GCLOUD: &[&str] = &["gcloud", "auth", "print-access-token"];
const AZ: &[&str] = &[
    "az",
    "account",
    "get-access-token",
    "--resource",
    "https://ai.azure.com",
    "--query",
    "accessToken",
    "-o",
    "tsv",
];

/// Asks where the key comes from and puts that in `provider`. Returns the key if it was pasted.
async fn key(
    ui: &mut dyn Dialogs,
    service: Service,
    name: &str,
    provider: &mut ProviderConfig,
    before: Option<String>,
) -> Result<Option<Option<String>>> {
    drop(before);
    provider.api_key = None;
    provider.api_key_command = Vec::new();
    provider.auth_header = (service == Service::AzureOpenai).then_some(AuthHeader::ApiKey);
    if provider.base_url.as_deref().is_some_and(sends_openly) {
        return Ok(Some(None));
    }
    let mut ways = vec![
        (
            KeyWay::Paste,
            Choice::new("Paste a key", "kept in the OS keyring"),
        ),
        (
            KeyWay::Env,
            Choice::new(
                "From an environment variable",
                "its name goes in the config",
            ),
        ),
        (
            KeyWay::Program,
            Choice::new(
                "From a program",
                "a password manager, a company's sign-in tool",
            ),
        ),
    ];
    match service {
        Service::Vertex => {
            ways.retain(|(way, _)| *way == KeyWay::Program);
            ways.insert(
                0,
                (
                    KeyWay::Run(GCLOUD),
                    Choice::new("gcloud's sign-in", GCLOUD.join(" ")),
                ),
            );
        }
        Service::Foundry | Service::AzureOpenai => ways.push((
            KeyWay::Run(AZ),
            Choice::new("The Azure CLI's sign-in", "az account get-access-token"),
        )),
        Service::OpenaiApi => ways.push((KeyWay::None, Choice::new("It needs no key", ""))),
        _ => {}
    }
    let choices = ways.iter().map(|(_, c)| c.clone()).collect();
    let picker = Picker::new("The key", "Where does smith get the key?", choices);
    let way = ways[or_back!(ui.pick(picker).await?)].0.clone();
    let mut pasted = None;
    match way {
        KeyWay::None => return Ok(Some(None)),
        KeyWay::Paste => {
            let page = match service {
                Service::Hosted(h) => format!(" You can make one at {}.", h.keys_page()),
                _ => String::new(),
            };
            let input = SecretInput::new(
                format!("{}: key", service.label()),
                format!(
                    "Paste the key.{page}\n\nIt is kept in the OS keyring, as keyring:{name}; the config file only \
                     names it."
                ),
            );
            pasted = Some(or_back!(ui.ask(input).await?));
            provider.api_key = Some(SecretRef::Keyring(name.to_owned()));
        }
        KeyWay::Env => {
            let body = "The variable's name. smith reads it each time it starts.";
            let reference = or_back!(
                ask(ui, "Environment variable", body, "", |var| {
                    format!("${{env:{var}}}")
                        .parse::<SecretRef>()
                        .map_err(|e| format!("{e}."))
                })
                .await?
            );
            provider.api_key = Some(reference);
        }
        KeyWay::Run(argv) => {
            provider.api_key_command = argv.iter().map(|&a| a.to_owned()).collect();
            provider.auth_header =
                (provider.kind == ProviderKind::Anthropic).then_some(AuthHeader::Authorization);
        }
        KeyWay::Program => {
            let body = "The program and its arguments, such as: op read op://Work/Claude/key\n\nIt must print the \
                        key and nothing else. It runs on your machine, outside the sandbox and without a shell, in \
                        your home folder.";
            provider.api_key_command = or_back!(
                ask(ui, "Program", body, "", |line| {
                    let argv = smith_core::split_args(line);
                    let program = argv.first().cloned().unwrap_or_default();
                    if program.is_empty()
                        || (program.contains(['/', '\\']) && !Path::new(&program).is_absolute())
                    {
                        Err("Start with a program's name or its full path.".into())
                    } else {
                        Ok(argv)
                    }
                })
                .await?
            );
        }
    }
    if service == Service::AnthropicApi {
        let picker = Picker::new(
            "The key's header",
            "How does the server take the key? Its documentation says.",
            vec![
                Choice::new("x-api-key", "as Anthropic does"),
                Choice::new("Authorization: Bearer", "as most gateways do"),
            ],
        );
        let bearer = or_back!(ui.pick(picker).await?) == 1;
        provider.auth_header = bearer.then_some(AuthHeader::Authorization);
    }
    Ok(Some(pasted))
}

/// The models to choose from, and what to say about the check.
#[derive(Debug, Default)]
struct Listed {
    models: Vec<(String, String)>,
    note: String,
}

/// Asks the provider for its models, which also tells whether the key works. An error is for the user; a server that
/// has no list isn't one.
async fn list(
    service: Service,
    name: &str,
    provider: &ProviderConfig,
    pasted: Option<&str>,
) -> Result<Listed, String> {
    let resolve = |reference: &SecretRef| resolve(reference, name, pasted);
    if let Service::Hosted(hosted) = service {
        let key = match &provider.api_key {
            Some(reference) => resolve(reference)
                .map_err(|e| format!("{e}."))?
                .expose()
                .to_owned(),
            None => smith_providers::printed_key(&provider.api_key_command).await?,
        };
        return Ok(Listed {
            models: hosted::list(hosted, &key).await?,
            note: "The key works. ".into(),
        });
    }
    let headers = smith_providers::credentials(name, provider, resolve)
        .await
        .map_err(|e| e.to_string())?;
    let claude: Vec<(String, String)> = {
        let prefix = models::bedrock_prefix(provider);
        ANTHROPIC_MODELS
            .iter()
            .map(|(m, detail)| (format!("{prefix}{m}"), (*detail).to_owned()))
            .collect()
    };
    let offered = |note: String| Listed {
        models: if speaks_claude(provider.kind) {
            claude.clone()
        } else {
            Vec::new()
        },
        note,
    };
    let base = provider.base_url.as_deref().unwrap_or_default();
    let url = match provider.kind {
        ProviderKind::Vertex => {
            return Ok(offered(
                "Google Cloud has no list to check against, so the first prompt shows whether it works. ".into(),
            ));
        }
        ProviderKind::Anthropic => format!("{base}/v1/models?limit=100"),
        _ => format!("{base}/models"),
    };
    let mut client = reqwest::Client::builder()
        .timeout(LIST_TIMEOUT)
        // A redirect would carry the key somewhere else.
        .redirect(reqwest::redirect::Policy::none());
    if models::is_loopback(base) {
        client = client.no_proxy();
    }
    let client = client.build().map_err(|e| e.to_string())?;
    let mut request = client.get(url);
    if provider.kind == ProviderKind::Anthropic {
        request = request.header("anthropic-version", "2023-06-01");
    }
    let response = request.headers(headers).send().await.map_err(|e| {
        let why = if e.is_timeout() {
            "it didn't answer in time".to_owned()
        } else {
            e.without_url().to_string()
        };
        format!("Couldn't reach {base}: {why}.")
    })?;
    let status = response.status().as_u16();
    if status == 401 {
        return Err("The server didn't accept the key (HTTP 401).".into());
    }
    if !(200..300).contains(&status) {
        // Not every server has a list, and a key may be good for models but not for listing them.
        return Ok(offered(format!(
            "The server has no list of models for this key (HTTP {status}), so the first prompt shows whether it \
             works. "
        )));
    }
    let body = models::read_bounded_text(response, 4 * 1024 * 1024).await;
    let json: Value = serde_json::from_str(&body.unwrap_or_default()).unwrap_or_default();
    let found: Vec<(String, String)> = json["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let name = m["display_name"].as_str().unwrap_or_default();
            Some((m["id"].as_str()?.to_owned(), name.to_owned()))
        })
        .collect();
    let note = "The server answered. ".to_owned();
    // Azure lists every model there is rather than what you deployed.
    if found.is_empty() || service == Service::AzureOpenai {
        return Ok(offered(note));
    }
    Ok(Listed {
        models: found,
        note,
    })
}

/// `reference`, or the key that was just pasted for it, which isn't stored yet.
fn resolve(reference: &SecretRef, name: &str, pasted: Option<&str>) -> Result<Secret, SecretError> {
    match (reference, pasted) {
        (SecretRef::Keyring(entry), Some(key)) if entry == name => {
            SecretRef::Env("KEY".into()).resolve_with(|_| Some(key.to_owned()))
        }
        _ => reference.resolve(),
    }
}

async fn model(ui: &mut dyn Dialogs, service: Service, listed: &Listed) -> Result<Option<String>> {
    if !listed.models.is_empty() {
        let mut choices: Vec<Choice> = listed
            .models
            .iter()
            .map(|(model, detail)| Choice::new(model, detail))
            .collect();
        choices.push(Choice::new("Another one…", "type its name"));
        let body = format!("{}Pick a model; /model switches later.", listed.note);
        let index = or_back!(
            ui.pick(Picker::new("Choose a model", body, choices).with_filter())
                .await?
        );
        if let Some((model, _)) = listed.models.get(index) {
            return Ok(Some(model.clone()));
        }
    }
    let what = match service {
        Service::AzureOpenai | Service::Foundry => "The name of your deployment.",
        _ => "The model's id, as the server calls it.",
    };
    ask(ui, "Model", &format!("{}{what}", listed.note), "", |m| {
        if m.chars().any(|c| c.is_whitespace() || c.is_control()) {
            Err("It can't have spaces.".into())
        } else {
            Ok(m.to_owned())
        }
    })
    .await
}

/// Shows what will be written and, if the user agrees, stores the key and writes the config. `false`: they went back.
async fn save(
    ui: &mut dyn Dialogs,
    path: &Path,
    keys: &dyn Keys,
    added: &Added,
    key: Option<&str>,
) -> Result<bool> {
    let name = &added.name;
    let mut body = format!(
        "Added to {}:\n\n{}",
        path.display(),
        models::provider_text(name, &added.config)?
    );
    if key.is_some() {
        body.push_str(&format!(
            "\nThe key goes in the OS keyring as keyring:{name}"
        ));
        body.push_str(if keys.has(name) {
            ", in place of the one that is there now."
        } else {
            "."
        });
    }
    if let Some(program) = added.config.api_key_command.first() {
        body.push_str(&format!(
            "\nsmith runs {program} outside the sandbox every few minutes while it is used."
        ));
    }
    let picker = Picker::new(
        "Save this provider?",
        body,
        vec![Choice::new("Save and use it", ""), Choice::new("Back", "")],
    );
    if ui.pick(picker).await? != Some(0) {
        return Ok(false);
    }
    // The config first as text, so a config that can't take it leaves the keyring alone.
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let text = models::with_provider(&existing, name, &added.config)?;
    smith_config::validate_user_layer(&text).context("the result wouldn't be a valid config")?;
    if let Some(key) = key {
        keys.store(name, key).map_err(|e| {
            anyhow!(
                "the OS keyring didn't take the key ({e}), so nothing was saved; the key can also come from an \
                 environment variable"
            )
        })?;
    }
    models::write_config(path, &text)?;
    Ok(true)
}

#[cfg(test)]
mod tests;
