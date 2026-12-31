//! What a connected MCP server offers besides tools: prompts the user runs as slash commands, and resources they
//! attach to a prompt. The session and the frontends see servers through [`Server`], so they needn't know the
//! protocol.
//!
//! Both are for the user to ask for, by typing the server's name: nothing here runs because a model wrote it. What
//! comes back is the server's text, though, and is presented as such.

use std::fmt::Debug;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;

/// An image a server sent, base64-encoded and not checked yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerImage {
    pub media_type: String,
    pub data: String,
}

/// Text and images from a server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerContent {
    pub text: String,
    pub images: Vec<ServerImage>,
}

/// Where a tool leaves the images of its result, next to the text it returns. See [`crate::IMAGE_SINK`].
pub type ImageSink = Arc<Mutex<Vec<ServerImage>>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerPrompt {
    /// Typed after `/`: `server:prompt`.
    pub command: String,
    /// The prompt's name as the server knows it.
    pub name: String,
    pub description: String,
    pub arguments: Vec<PromptArgument>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptArgument {
    pub name: String,
    pub required: bool,
}

pub trait Server: Send + Sync + Debug {
    fn name(&self) -> &str;
    fn prompts(&self) -> &[ServerPrompt];
    /// The addresses of the resources it listed when it started; it may answer for others too.
    fn resources(&self) -> &[String];
    /// Whether it has resources at all.
    fn offers_resources(&self) -> bool;
    /// The text of `prompt` (its [`ServerPrompt::name`]) with `arguments` filled in by the server.
    fn get_prompt(
        &self,
        prompt: &str,
        arguments: Vec<(String, String)>,
    ) -> BoxFuture<'static, Result<ServerContent, String>>;
    fn read_resource(&self, uri: &str) -> BoxFuture<'static, Result<ServerContent, String>>;
}
