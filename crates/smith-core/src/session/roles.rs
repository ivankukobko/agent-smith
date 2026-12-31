//! Other models for some of the work (`[models]`): subagents, summaries, and a model that stands in for the
//! chat's own for a while (plan mode).

use std::sync::Arc;
use std::time::Duration;

use smith_providers::LlmProvider;

use super::{Session, SessionConfig, SessionTemplate};

/// How long a local server may take to say what context a model is loaded with.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// A model that does one kind of work in place of the chat's.
#[derive(Debug, Clone)]
pub struct RoleModel {
    /// `provider/model`, as the user knows it.
    pub id: String,
    pub provider: Arc<dyn LlmProvider>,
    /// The model's own settings. The limits and the system prompt come from the session it works for.
    pub config: SessionConfig,
    /// See [`Session::set_context_probe`].
    pub context_probe: Option<(Arc<dyn crate::ContextProbe>, Option<u64>)>,
}

impl RoleModel {
    /// The context window to fit requests in: what the model's server has loaded, else the configured one.
    pub(super) async fn window(&self) -> Option<u64> {
        match &self.context_probe {
            Some((probe, _)) => loaded_context(probe.as_ref())
                .await
                .map(|loaded| loaded.tokens)
                .or(self.config.context_window),
            None => self.config.context_window,
        }
    }
}

/// What `probe`'s server has loaded; `None` when it doesn't answer in time.
pub(super) async fn loaded_context(
    probe: &dyn crate::ContextProbe,
) -> Option<crate::LoadedContext> {
    tokio::time::timeout(PROBE_TIMEOUT, probe.loaded_context())
        .await
        .ok()
        .flatten()
}

/// The models for work done in the background of a chat; the chat's model does what has none.
#[derive(Debug, Clone, Default)]
pub struct RoleModels {
    /// Runs subagents.
    pub subagent: Option<RoleModel>,
    /// Writes the summary when the conversation is compacted.
    pub compact: Option<RoleModel>,
}

/// The chat's own model while another stands in for it (see [`Session::lend_to`]).
#[derive(Debug, Clone)]
pub(super) struct OwnModel {
    provider: Arc<dyn LlmProvider>,
    config: SessionConfig,
    context_probe: Option<(Arc<dyn crate::ContextProbe>, Option<u64>)>,
    /// What this model was sent of the conversation, so a summary isn't lost by a look at another mode. Kept in
    /// step with the conversation wherever that is cut or rewritten.
    pub view: Option<crate::ContextView>,
}

impl OwnModel {
    /// The same, for a session with an empty conversation.
    pub fn without_view(&self) -> Self {
        Self {
            view: None,
            ..self.clone()
        }
    }
}

impl SessionTemplate {
    /// Makes sessions that run on `model`.
    pub(super) fn use_model(&mut self, model: &RoleModel) {
        self.provider = model.provider.clone();
        self.config = SessionConfig {
            limits: self.config.limits.clone(),
            system_prompt: crate::prompt::on_model(&self.config.system_prompt, &model.id),
            ..model.config.clone()
        };
        self.context_probe = model.context_probe.clone();
        self.own_model = None;
    }
}

impl Session {
    /// Has `roles` do their work in place of this session's model.
    #[must_use]
    pub fn with_role_models(mut self, roles: RoleModels) -> Self {
        self.roles = Arc::new(roles);
        self
    }

    /// Uses `model` for the next prompts, until [`Session::take_back`] returns to the model used now. Switching
    /// models in between forgets that one: the user's choice stays.
    pub fn lend_to(&mut self, model: &RoleModel) {
        let own = self.own_model.take().unwrap_or_else(|| {
            Box::new(OwnModel {
                provider: self.provider.clone(),
                config: self.config.clone(),
                context_probe: self.context_probe.clone(),
                view: self.view.clone(),
            })
        });
        let config = SessionConfig {
            limits: self.config.limits.clone(),
            system_prompt: crate::prompt::on_model(&self.config.system_prompt, &model.id),
            ..model.config.clone()
        };
        self.switch_model(model.provider.clone(), config);
        self.context_probe = model.context_probe.clone();
        self.own_model = Some(own);
    }

    /// Returns to the model used before [`Session::lend_to`], with its settings and what it was sent of the
    /// conversation. Whether there was one to return to.
    pub fn take_back(&mut self) -> bool {
        let Some(own) = self.own_model.take() else {
            return false;
        };
        let config = SessionConfig {
            limits: self.config.limits.clone(),
            system_prompt: self.config.system_prompt.clone(),
            ..own.config
        };
        self.switch_model(own.provider, config);
        self.context_probe = own.context_probe;
        self.view = own.view;
        true
    }
}
