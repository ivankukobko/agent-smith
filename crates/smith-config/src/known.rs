//! What smith knows about hosted models without being told: prices and context windows. A model's entry under
//! `[providers.<name>.models]` overrides any of it, field by field.
//!
//! Prices are USD per million tokens as the providers listed them in December 2026; they change, so set them in
//! config when it matters. Only first-party APIs are covered: proxies and local servers price their own way.

use crate::ProviderKind;

/// Built-in facts about a model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KnownModel {
    pub input_usd_per_mtok: f64,
    pub output_usd_per_mtok: f64,
    /// Price of input read from the prompt cache.
    pub cached_input_usd_per_mtok: f64,
    /// Higher prices for requests whose prompt is longer than a threshold.
    pub long_context: Option<LongContextPrice>,
    pub context_window: Option<u64>,
    pub max_output_tokens: Option<u64>,
}

/// Prices for every token of a request whose input is over `above_input_tokens`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LongContextPrice {
    pub above_input_tokens: u64,
    pub input_usd_per_mtok: f64,
    pub output_usd_per_mtok: f64,
    pub cached_input_usd_per_mtok: f64,
}

const M: u64 = 1_000_000;
const K128: u64 = 128_000;

const fn claude(input: f64, output: f64, cached: f64, window: u64, max_out: u64) -> KnownModel {
    KnownModel {
        input_usd_per_mtok: input,
        output_usd_per_mtok: output,
        cached_input_usd_per_mtok: cached,
        long_context: None,
        context_window: Some(window),
        max_output_tokens: Some(max_out),
    }
}

/// Anthropic's models by alias. Cache writes are counted as ordinary input (they cost 1.25× that).
const ANTHROPIC: &[(&str, KnownModel)] = &[
    ("claude-fable-5-2", claude(8.0, 40.0, 0.20, M, K128)),
    ("claude-fable-5-1", claude(10.0, 50.0, 0.25, M, K128)),
    ("claude-fable-5", claude(10.0, 50.0, 1.0, M, K128)),
    ("claude-opus-5-6", claude(4.0, 20.0, 0.20, M, K128)),
    ("claude-opus-5-5", claude(4.0, 20.0, 0.20, M, K128)),
    ("claude-opus-5", claude(5.0, 25.0, 0.50, M, K128)),
    ("claude-opus-4-8", claude(5.0, 25.0, 0.50, M, K128)),
    ("claude-opus-4-7", claude(5.0, 25.0, 0.50, M, K128)),
    ("claude-opus-4-6", claude(5.0, 25.0, 0.50, M, K128)),
    ("claude-sonnet-5-6", claude(2.0, 10.0, 0.10, M, K128)),
    ("claude-sonnet-5-5", claude(2.0, 10.0, 0.10, M, K128)),
    ("claude-sonnet-5", claude(2.0, 10.0, 0.20, M, K128)),
    ("claude-sonnet-4-6", claude(3.0, 15.0, 0.30, M, K128)),
    (
        "claude-haiku-5-5",
        KnownModel {
            long_context: Some(LongContextPrice {
                above_input_tokens: 100_000,
                input_usd_per_mtok: 0.50,
                output_usd_per_mtok: 2.50,
                cached_input_usd_per_mtok: 0.05,
            }),
            ..claude(0.10, 0.50, 0.01, M, K128)
        },
    ),
    ("claude-haiku-4-5", claude(1.0, 5.0, 0.10, 200_000, 64_000)),
];

const OPENAI: &[(&str, KnownModel)] = &[(
    "gpt-5.2",
    KnownModel {
        input_usd_per_mtok: 1.75,
        output_usd_per_mtok: 14.0,
        cached_input_usd_per_mtok: 0.175,
        long_context: None,
        context_window: None,
        max_output_tokens: None,
    },
)];

/// The built-in entry for `model` on a `kind` provider, if any. Dated ids (`claude-haiku-4-5-20251001`,
/// `gpt-5.2-2025-12-11`), `-latest` and the clouds' spellings (`anthropic.claude-…` on Bedrock, `…@20251001` on
/// Vertex) match their alias.
pub fn known_model(kind: ProviderKind, model: &str) -> Option<KnownModel> {
    let table = match kind {
        ProviderKind::Anthropic | ProviderKind::Vertex => ANTHROPIC,
        ProviderKind::Openai => OPENAI,
        ProviderKind::OpenaiCompatible | ProviderKind::Gemini => return None,
    };
    let id = alias(model);
    table.iter().find(|(name, _)| *name == id).map(|(_, m)| *m)
}

fn alias(model: &str) -> &str {
    let id = model.strip_prefix("anthropic.").unwrap_or(model);
    let id = id.strip_suffix("-latest").unwrap_or(id);
    let is_digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    // -YYYYMMDD, @YYYYMMDD
    if let Some((head, tail)) = id.rsplit_once(['-', '@'])
        && is_digits(tail, 8)
    {
        return head;
    }
    // -YYYY-MM-DD
    let parts: Vec<&str> = id.rsplitn(4, '-').collect();
    if let [day, month, year, head] = parts[..]
        && is_digits(year, 4)
        && is_digits(month, 2)
        && is_digits(day, 2)
    {
        return head;
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_and_dated_ids_match() {
        let haiku =
            known_model(ProviderKind::Anthropic, "claude-haiku-4-5-20251001").expect("haiku");
        assert_eq!(haiku.input_usd_per_mtok, 1.0);
        assert_eq!(haiku.context_window, Some(200_000));
        assert_eq!(
            known_model(ProviderKind::Anthropic, "claude-opus-5-5").map(|m| m.output_usd_per_mtok),
            Some(20.0)
        );
        assert_eq!(
            known_model(ProviderKind::Anthropic, "claude-opus-5-6").map(|m| m.input_usd_per_mtok),
            Some(4.0)
        );
        assert_eq!(
            known_model(ProviderKind::Anthropic, "claude-sonnet-5-6").map(|m| m.input_usd_per_mtok),
            Some(2.0)
        );
        assert!(
            known_model(ProviderKind::Anthropic, "claude-opus-5")
                .is_some_and(|m| m.input_usd_per_mtok == 5.0),
            "not confused with 5-5"
        );
        assert!(known_model(ProviderKind::Openai, "gpt-5.2-2025-12-11").is_some());
        assert_eq!(
            known_model(ProviderKind::Anthropic, "claude-unknown-9"),
            None
        );
        // A proxy or local server sets its own prices.
        assert_eq!(known_model(ProviderKind::OpenaiCompatible, "gpt-5.2"), None);
        let opus = known_model(ProviderKind::Anthropic, "claude-opus-5-5");
        assert_eq!(
            known_model(ProviderKind::Anthropic, "anthropic.claude-opus-5-5"),
            opus
        );
        let haiku = known_model(ProviderKind::Anthropic, "claude-haiku-4-5");
        assert_eq!(
            known_model(ProviderKind::Vertex, "claude-haiku-4-5@20251001"),
            haiku
        );
    }
}
