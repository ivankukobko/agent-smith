//! Token usage and cost pricing for [`Session`].

use smith_providers::Usage;

use super::Session;

/// What writing input to the prompt cache costs, as a multiple of the input price: Anthropic's for the default
/// five-minute cache, the only one smith asks for (and Anthropic the only provider that reports cache writes).
const CACHE_WRITE_PRICE_FACTOR: f64 = 1.25;

/// Price per million tokens, for cost limits.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Price {
    pub input_usd_per_mtok: f64,
    pub output_usd_per_mtok: f64,
    /// Input read from the prompt cache; `None`: the input price.
    pub cached_input_usd_per_mtok: Option<f64>,
    /// Other prices for a request with a long prompt.
    pub long_context: Option<smith_config::LongContextPrice>,
}

impl Price {
    /// What one request cost.
    pub(super) fn cost(&self, usage: Usage) -> f64 {
        let (input, output, cached) = match self.long_context {
            Some(long) if usage.input_tokens > long.above_input_tokens => (
                long.input_usd_per_mtok,
                long.output_usd_per_mtok,
                long.cached_input_usd_per_mtok,
            ),
            _ => (
                self.input_usd_per_mtok,
                self.output_usd_per_mtok,
                self.cached_input_usd_per_mtok
                    .unwrap_or(self.input_usd_per_mtok),
            ),
        };
        let cached_tokens = usage.cached_input_tokens.min(usage.input_tokens);
        let written_tokens = usage
            .cache_write_input_tokens
            .min(usage.input_tokens - cached_tokens);
        let plain_tokens = usage.input_tokens - cached_tokens - written_tokens;
        (plain_tokens as f64 * input
            + cached_tokens as f64 * cached
            + written_tokens as f64 * input * CACHE_WRITE_PRICE_FACTOR
            + usage.output_tokens as f64 * output)
            / 1_000_000.0
    }
}

impl Session {
    /// Session totals.
    pub fn usage(&self) -> Usage {
        self.usage
    }

    /// The input tokens of the latest request: how much of the context window the conversation fills. Zero
    /// before the first answer, and when the server doesn't report usage.
    pub fn context_tokens(&self) -> u64 {
        self.last_context_tokens
    }

    /// Spent so far; `None` while no model in this session had a price.
    pub fn cost_usd(&self) -> Option<f64> {
        self.cost.or(self.config.price.map(|_| 0.0))
    }

    pub(super) fn add_usage(&mut self, usage: Usage) {
        self.add_usage_at(usage, self.config.price);
    }

    /// Counts `usage` of a model that costs `price`, which needn't be the chat's.
    pub(super) fn add_usage_at(&mut self, usage: Usage, price: Option<Price>) {
        self.usage.add(usage);
        if let Some(price) = price {
            self.cost = Some(self.cost.unwrap_or(0.0) + price.cost(usage));
        }
    }
}
