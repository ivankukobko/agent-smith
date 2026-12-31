//! What the client can change in a session: the mode (approval mode or plan), the model, and the effort. Sent as
//! config options, and the mode also as the older session modes for clients without config options.

use agent_client_protocol::v1::schema as acp;
use futures_util::future::BoxFuture;
use smith_config::Effort;
use smith_core::Session;

/// Model and mode switching, which need the host's config. The CLI implements it; without it a session offers
/// only the effort.
pub trait SessionControls: Send + Sync + std::fmt::Debug + 'static {
    /// The models to offer, as `provider/model` ids with a short description. May take a moment: it can ask
    /// local servers what they have loaded.
    fn models(&self) -> BoxFuture<'static, Vec<(String, String)>>;

    /// Switches `session` to model `id`, keeping its conversation.
    fn switch_model(&self, id: &str, session: &mut Session) -> Result<(), String>;

    /// The model the session uses now, when the host knows. Changing modes can change it.
    fn model(&self) -> Option<String> {
        None
    }

    /// What the user should know since the model was switched and wasn't told yet.
    fn new_notices(&self) -> Vec<String> {
        Vec::new()
    }

    /// Puts `session` in mode `mode`, one of [`MODES`]' ids.
    fn set_mode(&self, mode: &str, session: &mut Session) -> Result<(), String>;
}

/// The modes: id, name, what it lets the agent do.
pub const MODES: [(&str, &str, &str); 5] = [
    ("ask", "Ask", "Asks before each edit and command"),
    (
        "auto-edit",
        "Auto-edit",
        "Edits without asking; asks before commands",
    ),
    (
        "auto",
        "Auto",
        "Edits and runs sandboxed commands without asking",
    ),
    ("plan", "Plan", "Reads and proposes a plan; changes nothing"),
    ("read-only", "Read-only", "Only reads"),
];

pub(crate) const MODE: &str = "mode";
pub(crate) const MODEL: &str = "model";
pub(crate) const EFFORT: &str = "effort";

/// A session's current choices.
#[derive(Debug, Clone)]
pub(crate) struct Choices {
    pub mode: String,
    /// `provider/model`, as saved conversations record it.
    pub model: String,
    /// What the client may switch to; the current model only, until the host has listed them.
    pub models: Vec<(String, String)>,
    pub effort: Option<Effort>,
}

impl Choices {
    pub fn modes(&self) -> acp::SessionModeState {
        acp::SessionModeState::new(
            self.mode.clone(),
            MODES
                .iter()
                .map(|(id, name, about)| acp::SessionMode::new(*id, *name).description(*about))
                .collect(),
        )
    }

    /// The config options; with `switching`, the mode and the model too.
    pub fn options(&self, switching: bool) -> Vec<acp::SessionConfigOption> {
        let mut options = Vec::new();
        if switching {
            options.push(
                acp::SessionConfigOption::select(
                    MODE,
                    "Mode",
                    self.mode.clone(),
                    MODES
                        .iter()
                        .map(|(id, name, about)| {
                            acp::SessionConfigSelectOption::new(*id, *name).description(*about)
                        })
                        .collect::<Vec<_>>(),
                )
                .description("What the agent may do without asking")
                .category(acp::SessionConfigOptionCategory::Mode),
            );
            let mut models: Vec<acp::SessionConfigSelectOption> = Vec::new();
            if !self.models.iter().any(|(id, _)| *id == self.model) {
                models.push(acp::SessionConfigSelectOption::new(
                    self.model.clone(),
                    self.model.clone(),
                ));
            }
            models.extend(self.models.iter().map(|(id, about)| {
                let option = acp::SessionConfigSelectOption::new(id.clone(), id.clone());
                if about.is_empty() {
                    option
                } else {
                    option.description(about.clone())
                }
            }));
            options.push(
                acp::SessionConfigOption::select(MODEL, "Model", self.model.clone(), models)
                    .category(acp::SessionConfigOptionCategory::Model),
            );
        }
        let mut efforts = vec![
            acp::SessionConfigSelectOption::new("default", "Default")
                .description("The model's own default"),
        ];
        efforts.extend(
            Effort::ALL
                .iter()
                .map(|e| acp::SessionConfigSelectOption::new(e.as_str(), capitalized(e.as_str()))),
        );
        options.push(
            acp::SessionConfigOption::select(
                EFFORT,
                "Effort",
                self.effort.map_or("default", Effort::as_str),
                efforts,
            )
            .description("How hard the model thinks before answering")
            .category(acp::SessionConfigOptionCategory::ThoughtLevel),
        );
        options
    }
}

fn capitalized(s: &str) -> String {
    let mut chars = s.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Reads an effort value: `default` or an [`Effort`].
pub(crate) fn parse_effort(value: &str) -> Result<Option<Effort>, String> {
    if value == "default" {
        return Ok(None);
    }
    Effort::parse(value)
        .map(Some)
        .ok_or_else(|| format!("unknown effort {value:?}: use default, off, low, medium or high"))
}
