//! Going back to before an earlier prompt: the conversation as it was then, and the files the agent changed
//! since put back from their checkpoints.

use serde::{Deserialize, Serialize};

/// Where a prompt starts in the conversation, and the checkpoint of the files it changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptMark {
    /// The prompt as the user wrote it (without attached files).
    pub text: String,
    /// The conversation before it: its messages, and the blocks in the last one (a prompt can join a trailing
    /// user message).
    pub messages: usize,
    pub blocks: usize,
    /// The checkpoints of the files changed from here to the next prompt, oldest first: this prompt's, then
    /// those of later prompts the conversation went back before (their changes came after this prompt). Empty
    /// without a checkpoint store.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checkpoints: Vec<String>,
}

/// A prompt the conversation can go back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewindPoint {
    /// Its place among the prompts, oldest first.
    pub index: usize,
    pub text: String,
    /// Files the agent changed in it and the prompts after it, not undone since.
    pub files: Vec<String>,
}

/// What a rewind did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rewound {
    /// The prompt gone back to, to edit and send again.
    pub prompt: String,
    pub restored: Vec<String>,
    /// Files the agent had created, deleted again.
    pub removed: Vec<String>,
}
