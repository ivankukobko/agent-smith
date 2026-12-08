//! LLM provider adapters (Phase 1).
//!
//! Planned: an `LlmProvider` trait with streaming, tool calls and reasoning blocks; adapters for Anthropic
//! Messages, OpenAI Responses + Chat Completions, Gemini, and any OpenAI-compatible server (Ollama, LM Studio,
//! llama.cpp, vLLM, OpenRouter). See `docs/adr/0006-connect-only-local-models.md`.

/// Token usage reported by a provider for one request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
}
