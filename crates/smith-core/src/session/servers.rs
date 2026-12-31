//! What connected servers add to a prompt: their prompts, run as `/server:prompt`, and their resources, attached as
//! `@server:uri`; and the images in their tools' results.
//!
//! The user asks for the first two by typing them, so there is no approval. What comes back is a server's text, which
//! the model is told, and is redacted like a tool result.

use smith_tools::{Server, ServerContent, ServerImage, ServerPrompt};

use super::*;
use crate::{CommandSource, CustomCommand};

/// Text attached from one resource, or sent for one prompt, at most.
const MAX_SERVER_TEXT_CHARS: usize = 100_000;

/// A line the user typed, ready to send.
#[derive(Debug, Clone, Default)]
pub struct PreparedPrompt {
    pub prompt: String,
    /// The command it came from, and what was typed: rewinding brings that back, and `@` mentions count only there,
    /// not in text from a file or a server.
    pub command: Option<CustomCommand>,
    pub typed: Option<String>,
    /// Images of a server's prompt.
    pub images: Vec<ContentBlock>,
}

impl Session {
    /// The connected servers whose prompts and resources the user can ask for.
    #[must_use]
    pub fn with_servers(mut self, servers: Vec<Arc<dyn Server>>) -> Self {
        self.servers = servers.into();
        self
    }

    /// What to send for `line`: the prompt of the custom command or the server's prompt it names, or `line` itself.
    /// The error says why a server's prompt couldn't be had; nothing should be sent then.
    pub async fn prepare_prompt(
        &self,
        line: String,
        cancel: &CancellationToken,
    ) -> Result<PreparedPrompt, String> {
        // Reading the command files is only worth it for a line that could name one.
        if crate::split_command(&line).is_none() {
            return Ok(PreparedPrompt {
                prompt: line,
                ..PreparedPrompt::default()
            });
        }
        let commands = tokio::task::spawn_blocking(self.commands_reader())
            .await
            .map_err(|e| format!("reading the custom commands failed: {e}"))?;
        let expanded = commands.prompt_for(line);
        let mut prepared = PreparedPrompt {
            command: expanded.command.cloned(),
            typed: expanded.typed,
            prompt: expanded.prompt,
            images: Vec::new(),
        };
        let from_server = |c: &&CustomCommand| c.source == CommandSource::Server;
        let Some(command) = prepared.command.as_ref().filter(from_server) else {
            return Ok(prepared);
        };
        let found = self.servers.iter().find_map(|s| {
            let prompt = s.prompts().iter().find(|p| p.command == command.name)?;
            Some((s, prompt))
        });
        let (server, prompt) = found.ok_or("the server is gone")?;
        let typed = prepared.typed.as_deref().unwrap_or_default();
        let args = crate::split_command(typed).map_or("", |(_, args)| args.trim());
        let (arguments, rest) = prompt_arguments(prompt, args)?;
        let content = answer(server.get_prompt(&prompt.name, arguments), cancel)
            .await
            .map_err(|e| format!("/{}: {e}", prompt.command))?;
        if content == ServerContent::default() {
            return Err(format!(
                "/{}: the server sent an empty prompt",
                prompt.command
            ));
        }
        let (text, images) = self.server_content(content);
        prepared.prompt = format!(
            "I ran the prompt `{}` of the MCP server `{}`. The server wrote the text below, not me.\n\n{text}",
            prompt.name,
            server.name(),
        );
        if !rest.is_empty() {
            prepared.prompt.push_str(&format!("\n\nFrom me: {rest}"));
        }
        prepared.images = images;
        Ok(prepared)
    }

    /// The server and the resource that `mention` (`server:uri`) names, if there is such a server.
    pub fn server_resource<'a>(&self, mention: &'a str) -> Option<(Arc<dyn Server>, &'a str)> {
        let (name, uri) = mention.split_once(':')?;
        let server = self
            .servers
            .iter()
            .find(|s| s.name() == name && s.offers_resources())?;
        (!uri.is_empty()).then(|| (server.clone(), uri))
    }

    /// The resources the servers listed, as they are mentioned (`server:uri`).
    pub fn server_resources(&self) -> Vec<String> {
        let mentions = self.servers.iter().flat_map(|s| {
            s.resources()
                .iter()
                .map(|uri| format!("{}:{uri}", s.name()))
        });
        // A mention ends at a space.
        mentions
            .filter(|m| !m.contains(|c: char| c.is_whitespace() || c.is_control()))
            .collect()
    }

    /// Reads a resource the user mentioned: its text, and the images the model takes.
    pub async fn read_server_resource(
        &self,
        server: &dyn Server,
        uri: &str,
        cancel: &CancellationToken,
    ) -> Result<(String, Vec<ContentBlock>), String> {
        let content = answer(server.read_resource(uri), cancel).await?;
        Ok(self.server_content(content))
    }

    fn server_content(&self, content: ServerContent) -> (String, Vec<ContentBlock>) {
        let mut text = self.redactor.redact_owned(content.text);
        if text.chars().nth(MAX_SERVER_TEXT_CHARS).is_some() {
            text = smith_util::truncate_chars(&text, MAX_SERVER_TEXT_CHARS);
            text.push_str("\n[agent-smith: the rest was cut]");
        }
        let images = self.take_images(content.images, &mut text);
        (text, images)
    }

    /// `images` as the model gets them. A line in `text` says what became of them: a model that doesn't take images
    /// would refuse the whole conversation from then on, so it gets none.
    pub(super) fn take_images(
        &self,
        images: Vec<ServerImage>,
        text: &mut String,
    ) -> Vec<ContentBlock> {
        if images.is_empty() {
            return Vec::new();
        }
        let sent = images.len();
        if !self.config.images {
            text.push_str(&format!(
                "\n[agent-smith: {sent} image(s) not passed on: this model isn't set up to take images]"
            ));
            return Vec::new();
        }
        let mut blocks = Vec::new();
        for (i, image) in images.into_iter().enumerate() {
            match ContentBlock::image_from_base64(&image.media_type, &image.data) {
                Ok(block) => blocks.push(block),
                Err(why) => text.push_str(&format!(
                    "\n[agent-smith: image {} not passed on: {why}]",
                    i + 1
                )),
            }
        }
        if !blocks.is_empty() {
            text.push_str(&format!(
                "\n[agent-smith: {} image(s) attached]",
                blocks.len()
            ));
        }
        blocks
    }
}

/// What a server answers, unless the user cancels first.
async fn answer(
    request: impl Future<Output = Result<ServerContent, String>>,
    cancel: &CancellationToken,
) -> Result<ServerContent, String> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err("cancelled".into()),
        content = request => content,
    }
}

/// The typed words as the prompt's arguments, in its order; the last takes the rest of the line. What is typed after
/// a prompt without arguments comes back separately.
fn prompt_arguments(
    prompt: &ServerPrompt,
    typed: &str,
) -> Result<(Vec<(String, String)>, String), String> {
    let Some(last) = prompt.arguments.len().checked_sub(1) else {
        return Ok((Vec::new(), typed.to_owned()));
    };
    let mut words = crate::commands::split_args(typed);
    if words.len() > last + 1 {
        let rest = words.split_off(last).join(" ");
        words.push(rest);
    }
    if let Some(missing) = prompt
        .arguments
        .iter()
        .skip(words.len())
        .find(|a| a.required)
    {
        return Err(format!(
            "/{} needs `{}`: type /{} {}",
            prompt.command,
            missing.name,
            prompt.command,
            crate::commands::prompt_hint(prompt).unwrap_or_default()
        ));
    }
    let names = prompt.arguments.iter().map(|a| a.name.clone());
    Ok((names.zip(words).collect(), String::new()))
}
