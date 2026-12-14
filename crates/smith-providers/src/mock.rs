//! A scripted provider for deterministic tests of the agent loop. No network.

use std::collections::VecDeque;
use std::sync::Mutex;

use futures_util::StreamExt;
use futures_util::stream;
use serde_json::Value;

use crate::{
    ChatRequest, EventStream, FinishReason, LlmProvider, ProviderError, StreamEvent, Usage,
};

/// One scripted model response.
#[derive(Debug, Clone)]
pub enum Step {
    Events(Vec<StreamEvent>),
    Fail(ProviderError),
    /// Sends these events, then fails (a stream that breaks partway, after reporting usage say).
    EventsThenFail(Vec<StreamEvent>, ProviderError),
    /// Never produces anything (for timeout tests).
    Hang,
}

impl Step {
    /// A final text answer using 10 input and 5 output tokens.
    pub fn text(text: &str) -> Self {
        Step::Events(vec![
            StreamEvent::TextDelta(text.to_owned()),
            StreamEvent::Usage(Usage {
                input_tokens: 10,
                output_tokens: 5,
                cached_input_tokens: 0,
                cache_write_input_tokens: 0,
            }),
            StreamEvent::Finish(FinishReason::EndTurn),
        ])
    }

    /// One tool call using 10 input and 5 output tokens.
    pub fn tool(id: &str, name: &str, input: Value) -> Self {
        Self::tools(&[(id, name, input)])
    }

    /// Several tool calls in one response.
    pub fn tools(calls: &[(&str, &str, Value)]) -> Self {
        let mut events: Vec<StreamEvent> = calls
            .iter()
            .map(|(id, name, input)| StreamEvent::ToolCall {
                id: (*id).to_owned(),
                name: (*name).to_owned(),
                input: input.clone(),
            })
            .collect();
        events.push(StreamEvent::Usage(Usage {
            input_tokens: 10,
            output_tokens: 5,
            cached_input_tokens: 0,
            cache_write_input_tokens: 0,
        }));
        events.push(StreamEvent::Finish(FinishReason::ToolUse));
        Step::Events(events)
    }
}

#[derive(Debug, Default)]
pub struct ScriptedProvider {
    steps: Mutex<VecDeque<Step>>,
    requests: Mutex<Vec<ChatRequest>>,
}

impl ScriptedProvider {
    pub fn new(steps: impl IntoIterator<Item = Step>) -> Self {
        Self {
            steps: Mutex::new(steps.into_iter().collect()),
            requests: Mutex::default(),
        }
    }

    /// Every request the agent sent, in order.
    pub fn requests(&self) -> Vec<ChatRequest> {
        self.requests.lock().map(|r| r.clone()).unwrap_or_default()
    }
}

impl LlmProvider for ScriptedProvider {
    fn name(&self) -> &str {
        "mock"
    }

    fn stream(&self, request: ChatRequest) -> EventStream {
        if let Ok(mut r) = self.requests.lock() {
            r.push(request);
        }
        let step = self.steps.lock().ok().and_then(|mut s| s.pop_front());
        match step {
            Some(Step::Events(events)) => stream::iter(events.into_iter().map(Ok)).boxed(),
            Some(Step::Fail(e)) => stream::iter([Err(e)]).boxed(),
            Some(Step::EventsThenFail(events, e)) => {
                stream::iter(events.into_iter().map(Ok).chain([Err(e)])).boxed()
            }
            Some(Step::Hang) => stream::pending().boxed(),
            None => {
                stream::iter([Err(ProviderError::Protocol("mock script exhausted".into()))]).boxed()
            }
        }
    }
}
