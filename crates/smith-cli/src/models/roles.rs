//! The models for some of the work (`[models]`): set up when a session starts, with what the user should know
//! about them.

use std::collections::{BTreeMap, BTreeSet};

use smith_config::Config;
use smith_core::{RoleModel, RoleModels};

use super::{context_probe, is_loopback};

/// Every role that has a model it can use.
#[derive(Debug, Clone, Default)]
pub(crate) struct Roles {
    /// For the session itself.
    pub background: RoleModels,
    /// Takes over in plan mode.
    pub plan: Option<RoleModel>,
}

impl Roles {
    /// The roles in `config`. One whose model can't be used (say, its key is missing) is taken out of `config`, so
    /// the chat's model does that work, and a notice says so. Doing it now means that changing modes or starting a
    /// subagent can't fail on it later.
    pub fn set_up(config: &mut Config) -> (Self, Vec<String>) {
        let mut notices = Vec::new();
        let mut set_up = |role: &str, model: &mut Option<String>, config: &Config| {
            let id = model.clone()?;
            match role_model(config, &id) {
                Ok(ready) => Some(ready),
                Err(e) => {
                    notices.push(format!(
                        "[models] {role} = \"{id}\" can't be used, so the chat's own model does that work: {e:#}"
                    ));
                    *model = None;
                    None
                }
            }
        };
        // `compact` first: whether the others' conversations are packed or summarized depends on it.
        let mut models = config.models.clone();
        let compact = set_up("compact", &mut models.compact, config);
        config.models.compact.clone_from(&models.compact);
        let subagent = set_up("subagent", &mut models.subagent, config);
        let plan = set_up("plan", &mut models.plan, config);
        config.models = models;
        let background = RoleModels { subagent, compact };
        (Self { background, plan }, notices)
    }
}

fn role_model(config: &Config, id: &str) -> anyhow::Result<RoleModel> {
    let setup = crate::setup::model_setup(config, id, None)?;
    let probe = context_probe(config, id, setup.configured_context);
    let configured = setup.configured_context;
    Ok(RoleModel {
        id: id.to_owned(),
        provider: setup.provider.clone(),
        context_probe: probe.map(|p| (p, configured)),
        // The session fills in its own prompt and limits.
        config: setup.session_config(String::new(), config.limits.clone()),
    })
}

/// The server on this machine that `id` runs on, if it does: its port.
fn local_server(config: &Config, id: &str) -> Option<u16> {
    let (provider, _) = id.split_once('/')?;
    let url = config.providers.get(provider)?.base_url.as_deref()?;
    is_loopback(url)
        .then(|| reqwest::Url::parse(url).ok()?.port_or_known_default())
        .flatten()
}

/// What the user should know about the roles in `config` for a chat on `chat`: that a chat on a local model sends
/// parts of itself elsewhere, and that one local server has to run several models.
pub(crate) fn notices(config: &Config, chat: &str) -> Vec<String> {
    let mut notices = Vec::new();
    if local_server(config, chat).is_some() {
        let away: Vec<String> = config
            .models
            .set()
            .filter(|(_, id)| local_server(config, id).is_none())
            .map(|(role, id)| {
                let what = match role {
                    "subagent" => "subagents' tasks and the files they read",
                    "compact" => "the conversation, when it is compacted,",
                    _ => "the conversation, in plan mode,",
                };
                format!("{what} to {id}")
            })
            .collect();
        if !away.is_empty() {
            notices.push(format!(
                "this chat's model runs on this machine, but [models] sends some of the work to others: {}",
                away.join("; ")
            ));
        }
    }
    let mut servers: BTreeMap<u16, BTreeSet<&str>> = BTreeMap::new();
    for id in std::iter::once(chat).chain(config.models.set().map(|(_, id)| id)) {
        if let Some(port) = local_server(config, id) {
            servers.entry(port).or_default().insert(id);
        }
    }
    for (port, ids) in servers.iter().filter(|(_, ids)| ids.len() > 1) {
        let ids: Vec<&str> = ids.iter().copied().collect();
        notices.push(format!(
            "the local server on port {port} runs several models for this chat ({}): they may not fit in memory \
             together, and loading them in turn is slow",
            ids.join(", ")
        ));
    }
    notices
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(models: &str) -> Config {
        toml::from_str(&format!(
            "[providers.ollama]\nkind = \"openai-compatible\"\nbase_url = \"http://localhost:11434/v1\"\n\
             [providers.same]\nkind = \"openai-compatible\"\nbase_url = \"http://127.0.0.1:11434/v1\"\n\
             [providers.away]\nkind = \"openai-compatible\"\nbase_url = \"https://models.example/v1\"\n\
             [providers.keyless]\nkind = \"anthropic\"\napi_key = \"${{env:SMITH_TEST_NO_SUCH_KEY}}\"\n\
             [models]\n{models}\n"
        ))
        .expect("config")
    }

    #[test]
    fn a_local_chat_is_told_what_leaves_the_machine() {
        let cfg = config("compact = \"away/a\"\nplan = \"ollama/chat\"");
        let told = notices(&cfg, "ollama/chat");
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("the conversation, when it is compacted, to away/a"));
        assert!(!told[0].contains("plan mode"), "{told:?}");
        assert!(notices(&cfg, "away/chat").is_empty());
    }

    #[test]
    fn two_models_on_one_local_server_are_pointed_out() {
        // `localhost` and `127.0.0.1` are the same server.
        let told = notices(&config("subagent = \"same/small\""), "ollama/chat");
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("ollama/chat, same/small"), "{told:?}");
        assert!(notices(&config("subagent = \"ollama/chat\""), "ollama/chat").is_empty());
    }

    /// A local model's summary takes minutes, a hosted one's doesn't: `auto = "remote"` goes by who writes it.
    #[test]
    fn who_writes_the_summary_decides_whether_to_pack() {
        let pack = |models: &str| {
            crate::setup::model_setup(&config(models), "ollama/chat", None)
                .expect("setup")
                .pack
        };
        assert!(pack(""));
        assert!(pack("compact = \"same/small\""));
        assert!(!pack("compact = \"away/a\""));
    }

    #[test]
    fn a_role_that_cannot_be_used_leaves_the_work_to_the_chat() {
        let mut cfg = config("subagent = \"keyless/x\"\ncompact = \"away/a\"");
        let (roles, told) = Roles::set_up(&mut cfg);
        assert!(roles.background.subagent.is_none());
        assert_eq!(roles.background.compact.expect("compact").id, "away/a");
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(
            told[0].contains("subagent = \"keyless/x\" can't be used"),
            "{told:?}"
        );
        assert_eq!(
            cfg.models.set().collect::<Vec<_>>(),
            [("compact", "away/a")]
        );
    }
}
