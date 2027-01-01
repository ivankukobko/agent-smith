//! The whole wizard with scripted answers, a fake server and a fake keyring.

use std::collections::VecDeque;
use std::io;
use std::sync::Mutex;

use futures_util::future::{FutureExt, LocalBoxFuture};
use smith_testkit::{FakeServer, Reply};

use super::*;

/// The answer to one question: part of a choice's label, a text, or going back.
#[derive(Debug, Clone, Copy)]
enum Answer<'a> {
    Pick(&'a str),
    Type(&'a str),
    Back,
}
use Answer::{Back, Pick, Type};

struct Script<'a> {
    answers: VecDeque<Answer<'a>>,
    /// Every title and body shown.
    seen: String,
}

impl Dialogs for Script<'_> {
    fn pick(&mut self, picker: Picker) -> LocalBoxFuture<'_, io::Result<Option<usize>>> {
        self.seen
            .push_str(&format!("{}\n{}\n", picker.title, picker.body));
        let answer = match self.answers.pop_front() {
            Some(Pick(label)) => {
                let at = picker.choices.iter().position(|c| c.label.contains(label));
                Some(at.unwrap_or_else(|| panic!("{label:?} isn't in {:?}", picker.choices)))
            }
            Some(Back) => None,
            other => panic!("{other:?} for {:?}", picker.title),
        };
        async move { Ok(answer) }.boxed_local()
    }

    fn ask(&mut self, input: SecretInput) -> LocalBoxFuture<'_, io::Result<Option<String>>> {
        self.seen
            .push_str(&format!("{}\n{}\n", input.title, input.body));
        let answer = match self.answers.pop_front() {
            Some(Type(text)) => Some(text.to_owned()),
            Some(Back) => None,
            other => panic!("{other:?} for {:?}", input.title),
        };
        async move { Ok(answer) }.boxed_local()
    }

    fn message(&mut self, _: &str) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct FakeKeys(Mutex<Vec<(String, String)>>, bool);

impl Keys for FakeKeys {
    fn has(&self, _: &str) -> bool {
        false
    }
    fn store(&self, name: &str, key: &str) -> Result<(), String> {
        if self.1 {
            return Err("locked".into());
        }
        smith_util::lock(&self.0).push((name.to_owned(), key.to_owned()));
        Ok(())
    }
}

struct Run {
    added: Result<Option<Added>>,
    /// The config file afterwards, if there is one.
    file: Option<String>,
    keys: Vec<(String, String)>,
    seen: String,
}

const BEFORE: &str = "# mine\ndefault_model = \"ollama/x\" # keep\n";

async fn run_with(keys: FakeKeys, answers: &[Answer<'_>]) -> Run {
    let tmp = tempfile::tempdir().expect("tmp");
    let path = tmp.path().join("config.toml");
    std::fs::write(&path, BEFORE).expect("write");
    let mut ui = Script {
        answers: answers.iter().copied().collect(),
        seen: String::new(),
    };
    let added = add(&mut ui, &Config::default(), &path, &keys).await;
    assert!(ui.answers.is_empty(), "left over: {:?}", ui.answers);
    let keys = smith_util::lock(&keys.0).clone();
    Run {
        added,
        file: std::fs::read_to_string(&path).ok(),
        keys,
        seen: ui.seen,
    }
}

async fn run(answers: &[Answer<'_>]) -> Run {
    run_with(FakeKeys::default(), answers).await
}

#[tokio::test]
async fn a_gateway_is_checked_saved_and_its_key_never_written_or_shown() {
    let models = Reply::status(200, r#"{"data":[{"id":"team/coder"},{"id":"team/small"}]}"#);
    let server = FakeServer::start(vec![Reply::status(401, "{}"), models])
        .await
        .expect("server");
    let url = format!("{}/v1", server.url);
    let run = run(&[
        Pick("OpenAI's API"),
        Type(&url),
        Type("Work!"),
        Type("work"),
        Pick("Paste"),
        Type("wrong-key-123"),
        Pick("Try again"),
        Pick("Paste"),
        Type("right-key-123"),
        Pick("team/coder"),
        Pick("Save"),
    ])
    .await;
    let added = run.added.expect("added").expect("not back");
    assert_eq!(added.id(), "work/team/coder");
    let sent: Vec<_> = server
        .requests()
        .iter()
        .map(|r| (r.path.clone(), r.header("authorization").map(str::to_owned)))
        .collect();
    assert_eq!(
        sent,
        ["wrong", "right"].map(|k| ("/v1/models".to_owned(), Some(format!("Bearer {k}-key-123"))))
    );
    assert_eq!(run.keys, [("work".to_owned(), "right-key-123".to_owned())]);
    let file = run.file.expect("file");
    assert!(file.starts_with(BEFORE), "{file}");
    for text in [&file, &run.seen] {
        assert!(!text.contains("key-123"), "{text}");
    }
    assert!(run.seen.contains("didn't accept the key"), "{}", run.seen);
    let config = smith_config::validate_user_layer(&file).expect("valid");
    assert_eq!(config.providers["work"], added.config);
    assert!(config.providers["work"].models.contains_key("team/coder"));
    assert_eq!(config.default_model.as_deref(), Some("ollama/x"));
}

#[tokio::test]
async fn claude_on_vertex_is_set_up_from_a_project_and_location() {
    for (location, host) in [
        ("global", "aiplatform.googleapis.com"),
        ("eu", "aiplatform.eu.rep.googleapis.com"),
        ("us-east5", "us-east5-aiplatform.googleapis.com"),
    ] {
        assert_eq!(
            vertex_url("p1", location),
            format!("https://{host}/v1/projects/p1/locations/{location}")
        );
    }
    // Any program stands in for gcloud: Vertex isn't contacted.
    let (line, argv): (_, &[&str]) = if cfg!(windows) {
        (
            r"C:\Windows\System32\cmd.exe /c echo 'a-token'",
            &[r"C:\Windows\System32\cmd.exe", "/c", "echo", "a-token"],
        )
    } else {
        ("/bin/echo 'a-token'", &["/bin/echo", "a-token"])
    };
    let run = run(&[
        Pick("Vertex"),
        Type("../evil"),
        Type("my-project"),
        Type("global"),
        Pick("From a program"),
        Type("./local.sh"),
        Type(line),
        Pick("claude-opus-5-5"),
        Pick("Save"),
    ])
    .await;
    let added = run.added.expect("added").expect("not back");
    assert_eq!(added.id(), "vertex/claude-opus-5-5");
    assert_eq!(added.config.api_key_command, argv);
    assert!(run.seen.contains("outside the sandbox"), "{}", run.seen);
    assert!(run.keys.is_empty());
    smith_config::validate_user_layer(&run.file.expect("file")).expect("valid");
}

#[tokio::test]
async fn going_back_or_a_locked_keyring_changes_nothing() {
    let server = || FakeServer::start(vec![Reply::status(404, "")]);
    let fake = server().await.expect("server");
    let start = [
        Pick("Anthropic's API"),
        Type(&fake.url),
        Type("gate"),
        Pick("Paste"),
        Type("some-key-123"),
        Pick("Bearer"),
        Pick("claude-sonnet-5-5"),
    ];
    let back = [&start[..], &[Back, Back]].concat();
    let run = run(&back).await;
    assert_eq!(run.added.expect("no error"), None);
    assert_eq!(run.file.as_deref(), Some(BEFORE));
    assert!(run.keys.is_empty());
    assert!(run.seen.contains("HTTP 404"), "{}", run.seen);
    let asked = &fake.requests()[0];
    assert_eq!(asked.header("authorization"), Some("Bearer some-key-123"));
    assert_eq!(asked.header("x-api-key"), None);

    let fake = server().await.expect("server");
    let mut answers = start.to_vec();
    answers[1] = Type(&fake.url);
    answers.push(Pick("Save"));
    let run = run_with(FakeKeys(Mutex::default(), true), &answers).await;
    let error = run.added.expect_err("no keyring").to_string();
    assert!(error.contains("locked"), "{error}");
    assert_eq!(run.file.as_deref(), Some(BEFORE));
}

#[test]
fn addresses_that_leak_or_mislead_are_refused() {
    for bad in [
        "ftp://x",
        "x.example",
        "https://",
        "https://me:secret@x.example",
        "https://x.example/v1?key=1",
    ] {
        server_url(bad, false).expect_err(bad);
    }
    server_url("http://gate.example", true).expect_err("the key would be readable on the way");
    server_url("http://127.0.0.1:1234", true).expect("this machine");
    server_url("http://10.0.0.5:8000/v1", false).expect("no key is sent there");
    let (url, name) = server_url("https://llm.acme.com/v1/", true).expect("fine");
    assert_eq!(
        (url.as_str(), name.as_str()),
        ("https://llm.acme.com/v1", "acme")
    );
}

#[test]
fn a_provider_is_added_to_a_config_as_it_is_read_back() {
    let mut provider = ProviderConfig {
        base_url: Some("https://x.example".into()),
        api_key_command: vec!["op".into(), "read".into(), "a \"b\"".into()],
        auth_header: Some(AuthHeader::ApiKey),
        ..ProviderConfig::new(ProviderKind::Openai)
    };
    provider.models.insert("m.1/x".into(), Default::default());
    let before = "[providers.ollama]\nkind = \"openai-compatible\" # local\nbase_url = \"http://localhost:11434/v1\"\n\n[limits]\nmax_turns = 5\n";
    let text = models::with_provider(before, "azure", &provider).expect("added");
    assert!(text.contains("# local"), "{text}");
    let config = smith_config::validate_user_layer(&text).expect("valid");
    assert_eq!(config.providers["azure"], provider, "{text}");
    models::with_provider(&text, "azure", &provider).expect_err("there is one already");
}
