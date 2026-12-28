# ADR 0006 — Local models are reached over HTTP, not embedded

- Status: accepted, amended 2026-12-28
- Date: 2026-12-08

## Context
Running inference in-process (linking llama.cpp) means GPU backends per OS (CUDA, ROCm, Metal, Vulkan), a much larger
binary, and losing the "no runtime dependencies" property. Mature local servers already exist.

## Decision
- Local models are used through OpenAI-compatible HTTP APIs: Ollama, LM Studio, llama.cpp `llama-server`, vLLM.
- A model capability registry (context window, tool calling, vision, pricing) lives in config, with built-in defaults.
- For models with weak native tool calling, the provider layer offers a fallback tool protocol (structured JSON/XML),
  using grammar-constrained decoding where the server supports it.
- Local providers get longer first-token timeouts and more aggressive context compaction.

## Consequences
- Users install a model server themselves; `smith doctor` will detect common ones.
- One OpenAI-compatible adapter covers local servers and hosted gateways (OpenRouter, Together, Groq…).

## Amendments
- 2026-12-28: The fallback tool protocol (`text_tools.rs`) reads tool calls out of the model's text. There is no
  grammar-constrained decoding.
