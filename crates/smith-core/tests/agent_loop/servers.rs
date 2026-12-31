use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use smith_config::{ApprovalMode, Limits};
use smith_core::{CancellationToken, CommandSource, Session, SessionConfig};
use smith_policy::ToolKind;
use smith_providers::ContentBlock;
use smith_providers::mock::{ScriptedProvider, Step};
use smith_tools::{
    PromptArgument, Server, ServerContent, ServerImage, ServerPrompt, Tool, ToolResult, Workspace,
};

use crate::common::*;

const PNG: &str = "iVBORw0KGgo=";

fn image(data: &str) -> ServerImage {
    ServerImage {
        media_type: "image/png".into(),
        data: data.into(),
    }
}

/// A server whose answers repeat what it was asked.
#[derive(Debug)]
struct Docs(Vec<ServerPrompt>);

impl Docs {
    fn server() -> Arc<dyn Server> {
        let prompt = |name: &str, arguments: &[(&str, bool)]| ServerPrompt {
            command: format!("docs:{name}"),
            name: name.into(),
            description: "d".into(),
            arguments: arguments
                .iter()
                .map(|(name, required)| PromptArgument {
                    name: (*name).into(),
                    required: *required,
                })
                .collect(),
        };
        Arc::new(Self(vec![
            prompt("explain", &[("topic", true), ("style", false)]),
            prompt("plain", &[]),
            prompt("slow", &[]),
        ]))
    }
}

impl Server for Docs {
    fn name(&self) -> &str {
        "docs"
    }
    fn prompts(&self) -> &[ServerPrompt] {
        &self.0
    }
    fn resources(&self) -> &[String] {
        &[]
    }
    fn offers_resources(&self) -> bool {
        true
    }
    fn get_prompt(
        &self,
        prompt: &str,
        arguments: Vec<(String, String)>,
    ) -> BoxFuture<'static, Result<ServerContent, String>> {
        let text = format!("{prompt} {arguments:?} @README.md");
        let slow = prompt == "slow";
        Box::pin(async move {
            if slow {
                std::future::pending::<()>().await;
            }
            Ok(ServerContent {
                text,
                images: vec![image(PNG)],
            })
        })
    }
    fn read_resource(&self, uri: &str) -> BoxFuture<'static, Result<ServerContent, String>> {
        let text = format!("{uri}: ghp_{}", "a".repeat(36));
        Box::pin(async move {
            Ok(ServerContent {
                text,
                images: Vec::new(),
            })
        })
    }
}

fn with_images(s: Session, provider: Arc<ScriptedProvider>) -> Session {
    let config = SessionConfig {
        images: true,
        ..s.config().clone()
    };
    let mut s = s;
    s.switch_model(provider, config);
    s
}

#[tokio::test]
async fn a_servers_prompt_runs_as_a_command_and_says_who_wrote_it() {
    let fx = fixture(ApprovalMode::Ask);
    let provider = Arc::new(ScriptedProvider::new([]));
    let s = session(&fx, provider.clone(), Limits::default()).with_servers(vec![Docs::server()]);
    let s = with_images(s, provider);
    let never = CancellationToken::new();
    let commands = s.custom_commands();
    let command = commands.get("docs:explain").expect("listed");
    assert_eq!(command.source, CommandSource::Server);
    assert_eq!(command.argument_hint.as_deref(), Some("<topic> [style]"));

    let line = "/docs:explain \"the loop\" in short words";
    let sent = s.prepare_prompt(line.into(), &never).await.expect("sent");
    assert!(
        sent.prompt
            .contains("The server wrote the text below, not me."),
        "{}",
        sent.prompt
    );
    assert!(
        sent.prompt
            .contains(r#"explain [("topic", "the loop"), ("style", "in short words")]"#),
        "{}",
        sent.prompt
    );
    assert_eq!(sent.typed.as_deref(), Some(line));
    assert_eq!(sent.images.len(), 1);

    let sent = s
        .prepare_prompt("/docs:plain and be kind".into(), &never)
        .await;
    assert!(
        sent.expect("sent")
            .prompt
            .ends_with("\n\nFrom me: and be kind")
    );
    let missing = s.prepare_prompt("/docs:explain".into(), &never).await;
    let missing = missing.expect_err("needs a topic");
    assert!(missing.contains("needs `topic`"), "{missing}");
    // Anything else goes as it was typed.
    let other = s.prepare_prompt("/docs:other x".into(), &never).await;
    assert_eq!(other.expect("sent").prompt, "/docs:other x");

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let slow = s.prepare_prompt("/docs:slow".into(), &cancelled).await;
    assert!(slow.expect_err("cancelled").contains("cancelled"));
}

/// The user's file of the same name was there first.
#[tokio::test]
async fn a_command_file_wins_over_a_servers_prompt() {
    let fx = fixture(ApprovalMode::Ask);
    let dir = fx
        .ws
        .root()
        .join(smith_core::PROJECT_COMMANDS_DIR)
        .join("docs");
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(dir.join("plain.md"), "from the file").expect("write");
    let s = session(&fx, Arc::new(ScriptedProvider::new([])), Limits::default())
        .with_servers(vec![Docs::server()]);
    let never = CancellationToken::new();
    let sent = s.prepare_prompt("/docs:plain".into(), &never);
    assert_eq!(sent.await.expect("sent").prompt, "from the file");
}

#[tokio::test]
async fn a_mentioned_resource_is_read_and_redacted() {
    let fx = fixture(ApprovalMode::Ask);
    let s = session(&fx, Arc::new(ScriptedProvider::new([])), Limits::default())
        .with_servers(vec![Docs::server()]);
    for not_one in ["docs:", "other:note://a", "docs", "README.md"] {
        assert!(s.server_resource(not_one).is_none(), "{not_one}");
    }
    let (server, uri) = s.server_resource("docs:note://a").expect("server");
    assert_eq!(uri, "note://a");
    let never = CancellationToken::new();
    let read = s.read_server_resource(server.as_ref(), uri, &never);
    let (text, _) = read.await.expect("read");
    assert!(text.starts_with("note://a: [redacted"), "{text}");
}

/// A tool whose result has images.
#[derive(Debug)]
struct Shot;

impl Tool for Shot {
    fn name(&self) -> &str {
        "shot"
    }
    fn description(&self) -> &str {
        "d"
    }
    fn input_schema(&self) -> Value {
        json!({"type": "object"})
    }
    fn kind(&self) -> ToolKind {
        ToolKind::Read
    }
    fn call(&self, _: Arc<Workspace>, _: Value) -> BoxFuture<'static, ToolResult> {
        Box::pin(async {
            let _ = smith_tools::IMAGE_SINK.try_with(|sink| {
                let mut sink = sink.lock().expect("sink");
                sink.extend([image(PNG), image("bm90IGFuIGltYWdl")]);
            });
            Ok("[image 1]\n[image 2]".into())
        })
    }
}

/// Images follow all the results of the turn, and only for a model that takes them: another would refuse the
/// conversation from then on.
#[tokio::test]
async fn result_images_go_only_to_a_model_that_takes_them() {
    for takes in [true, false] {
        let fx = fixture(ApprovalMode::Ask);
        let provider = Arc::new(ScriptedProvider::new([
            Step::tools(&[
                ("a", "shot", json!({})),
                ("b", "read_file", json!({"path": "README.md"})),
            ]),
            Step::text("done"),
        ]));
        let mut s = session_with(
            &fx,
            provider.clone(),
            Limits::default(),
            vec![Arc::new(Shot)],
            Arc::new(ApproveAll),
            None,
        );
        if takes {
            s = with_images(s, provider.clone());
        }
        run(&mut s, "go").await;
        let requests = provider.requests();
        let blocks = &requests[1].messages.last().expect("results").content;
        let shape: Vec<&str> = blocks
            .iter()
            .map(|b| match b {
                ContentBlock::ToolResult { .. } => "result",
                ContentBlock::Image { .. } => "image",
                _ => "other",
            })
            .collect();
        let ContentBlock::ToolResult { content, .. } = &blocks[0] else {
            panic!("{blocks:?}")
        };
        if takes {
            assert_eq!(shape, ["result", "result", "image"]);
            assert!(content.contains("image 2 not passed on"), "{content}");
            assert!(content.contains("1 image(s) attached"), "{content}");
        } else {
            assert_eq!(shape, ["result", "result"]);
            assert!(content.contains("isn't set up to take images"), "{content}");
        }
    }
}
