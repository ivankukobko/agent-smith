//! Provider-neutral conversation types.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
    },
    /// An image the user attached, base64-encoded (user messages only).
    Image {
        media_type: String,
        data: String,
    },
    /// The model's reasoning before the rest of its turn (Anthropic), sent back unchanged so the model keeps
    /// it across tool calls. `thinking` may be empty (the model's text omitted); the `signature` carries it.
    /// Valid only in the conversation and with the model that produced it: see `Message::strip_thinking`.
    Thinking {
        thinking: String,
        signature: String,
    },
    /// Reasoning the provider returns encrypted; sent back unchanged like [`ContentBlock::Thinking`].
    RedactedThinking {
        data: String,
    },
    /// A Responses API reasoning item (OpenAI's encrypted, or a local server's plain text), sent back as it
    /// came.
    Reasoning {
        item: serde_json::Value,
    },
}

impl ContentBlock {
    /// Whether this is reasoning to send back only to the model that wrote it.
    pub fn is_thinking(&self) -> bool {
        matches!(
            self,
            ContentBlock::Thinking { .. }
                | ContentBlock::RedactedThinking { .. }
                | ContentBlock::Reasoning { .. }
        )
    }
}

/// Largest image attached, in bytes: base64 makes it about 5 MB, the most hosted APIs take.
pub const MAX_IMAGE_BYTES: usize = 3_750_000;

impl ContentBlock {
    /// An image block from a file's bytes; the error says why it can't be one (not PNG, JPEG, GIF or WebP, or
    /// too large).
    pub fn image(bytes: &[u8]) -> Result<Self, String> {
        let media_type = image_type(bytes)
            .ok_or("not a PNG, JPEG, GIF or WebP image")?
            .to_owned();
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(format!(
                "{} KB is too large (at most {} KB)",
                bytes.len() / 1000,
                MAX_IMAGE_BYTES / 1000
            ));
        }
        use base64::Engine;
        Ok(Self::Image {
            media_type,
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        })
    }

    /// Validates base64-encoded image bytes and their magic header against `claimed_mime`.
    pub fn image_from_base64(claimed_mime: &str, data: &str) -> Result<Self, String> {
        if !matches!(
            claimed_mime,
            "image/png" | "image/jpeg" | "image/gif" | "image/webp"
        ) {
            return Err(format!("{claimed_mime} isn't supported"));
        }
        // Quick length check before decoding to avoid allocating huge buffers.
        if data.len() / 4 * 3 > MAX_IMAGE_BYTES + 3 {
            return Err("too large".into());
        }
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data.trim())
            .map_err(|_| "invalid base64".to_owned())?;
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err("too large".into());
        }
        let detected = image_type(&bytes)
            .ok_or_else(|| "not a supported PNG, JPEG, GIF or WebP image".to_owned())?;
        if detected != claimed_mime {
            return Err(format!(
                "data is {detected}, which does not match declared {claimed_mime}"
            ));
        }
        Ok(Self::Image {
            media_type: detected.to_owned(),
            data: base64::engine::general_purpose::STANDARD.encode(&bytes),
        })
    }
}

/// The image type, from the file's first bytes.
pub fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<ContentBlock>,
}

impl Message {
    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
        }
    }

    /// Concatenated text blocks.
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }
}

/// A tool offered to the model.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatRequest {
    /// Model name as the provider knows it (without our `provider/` prefix).
    pub model: String,
    pub system: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDef>,
    pub max_output_tokens: u32,
    /// How hard the model thinks; `None` sends nothing, leaving the model's default.
    pub effort: Option<smith_config::Effort>,
}

/// Token counts. Events carry increments; the core sums them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Part of `input_tokens` served from the provider's prompt cache.
    pub cached_input_tokens: u64,
    /// Part of `input_tokens` written to the provider's prompt cache, which Anthropic bills above the input price.
    pub cache_write_input_tokens: u64,
}

impl Usage {
    pub fn total(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }

    pub fn add(&mut self, other: Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cached_input_tokens += other.cached_input_tokens;
        self.cache_write_input_tokens += other.cache_write_input_tokens;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    Other(String),
}

/// What a provider stream yields. Tool calls are emitted whole, after their arguments finished streaming.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    TextDelta(String),
    /// The model's visible thinking (Ollama `reasoning`, vLLM `reasoning_content`, Anthropic thinking).
    /// Shown to frontends.
    ReasoningDelta(String),
    /// A whole reasoning block to keep in the conversation and send back ([`ContentBlock::Thinking`] or
    /// [`ContentBlock::RedactedThinking`]), after its text streamed as `ReasoningDelta`s.
    Thinking(ContentBlock),
    ToolCall {
        id: String,
        name: String,
        input: Value,
    },
    Usage(Usage),
    Finish(FinishReason),
}
