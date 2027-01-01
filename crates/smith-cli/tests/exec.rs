//! `smith exec` end to end: the real binary against a fake OpenAI-compatible server.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use smith_testkit::{FakeServer, Reply};

const TOOL_CALL: &str = concat!(
    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"README.md\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":10}}\n\n",
    "data: [DONE]\n\n",
);
const ANSWER: &str = concat!(
    "data: {\"choices\":[{\"delta\":{\"content\":\"The answer \"}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{\"content\":\"is 42.\"},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":150,\"completion_tokens\":5}}\n\n",
    "data: [DONE]\n\n",
);

struct Fx {
    _tmp: tempfile::TempDir,
    work: PathBuf,
    user: PathBuf,
}

fn fixture(server_url: &str, extra_config: &str) -> Fx {
    let tmp = tempfile::tempdir().expect("tempdir");
    let work = tmp.path().join("repo");
    let user = tmp.path().join("user");
    fs::create_dir_all(work.join(".git")).expect("mkdir");
    fs::create_dir_all(&user).expect("mkdir");
    fs::write(work.join("README.md"), "The answer is 42.\n").expect("write");
    fs::write(
        user.join("config.toml"),
        format!(
            "default_model = \"fake/test-model\"\n{extra_config}\n[providers.fake]\nkind = \"openai-compatible\"\nbase_url = \"{server_url}/v1\"\n\
             [providers.fake.models.test-model]\ninput_usd_per_mtok = 1.0\noutput_usd_per_mtok = 2.0\n"
        ),
    )
    .expect("write");
    Fx {
        _tmp: tmp,
        work,
        user,
    }
}

async fn smith(cwd: &Path, user: &Path, args: &[&str]) -> Output {
    let (cwd, user) = (cwd.to_owned(), user.to_owned());
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_smith"))
            .args(&args)
            .current_dir(cwd)
            .env("AGENT_SMITH_STATE_DIR", user.join("state"))
            .env("AGENT_SMITH_CONFIG_DIR", user)
            .env("SMITH_TEST_KEY", "test-key")
            .env_remove("AGENT_SMITH_MODEL")
            .env_remove("AGENT_SMITH_APPROVAL")
            .output()
            .expect("run smith")
    })
    .await
    .expect("join")
}

/// A Gemini session gets past its first tool call: the call goes back with its thought
/// signature, without which the API answers 400 "Function call is missing a thought_signature".
#[tokio::test(flavor = "multi_thread")]
async fn gemini_tool_calls_keep_their_thought_signature() {
    let signed = TOOL_CALL.replace(
        "\"id\":\"call_1\",",
        "\"id\":\"call_1\",\"extra_content\":{\"google\":{\"thought_signature\":\"SIG\"}},",
    );
    let server = FakeServer::start_model_api(vec![Reply::sse(&signed), Reply::sse(ANSWER)])
        .await
        .expect("server");
    let fx = fixture(&server.url, "");
    fs::write(
        fx.user.join("config.toml"),
        format!(
            "default_model = \"google/gemini-3-pro-preview\"\n[providers.google]\nkind = \"gemini\"\n\
             api_key = \"${{env:SMITH_TEST_KEY}}\"\nbase_url = \"{}/v1\"\n",
            server.url
        ),
    )
    .expect("write");
    let out = smith(&fx.work, &fx.user, &["exec", "what is the answer?"]).await;
    assert!(out.status.success(), "{out:?}");
    let chats: Vec<Value> = server
        .requests()
        .iter()
        .filter(|r| r.path.ends_with("/chat/completions"))
        .map(smith_testkit::RecordedRequest::json)
        .collect();
    assert_eq!(chats.len(), 2);
    let call = chats[1]["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|m| m["role"] == "assistant")
        .expect("the call");
    assert_eq!(
        call["tool_calls"][0]["extra_content"]["google"]["thought_signature"], "SIG",
        "{call}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn exec_json_runs_a_tool_and_answers() {
    let server = FakeServer::start_model_api(vec![Reply::sse(TOOL_CALL), Reply::sse(ANSWER)])
        .await
        .expect("server");
    let fx = fixture(&server.url, "");
    let out = smith(
        &fx.work,
        &fx.user,
        &["exec", "--json", "what", "is", "the", "answer?"],
    )
    .await;
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");

    let lines: Vec<Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).expect("json line"))
        .collect();
    let types: Vec<&str> = lines
        .iter()
        .map(|l| l["type"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        types,
        [
            "turn_started",
            "usage",
            "tool_call",
            "tool_result",
            "turn_started",
            "text_delta",
            "text_delta",
            "usage",
            "result"
        ]
    );
    assert_eq!(lines[2]["input"]["path"], "README.md");
    assert_eq!(lines[3]["is_error"], false);
    let result = lines.last().expect("result");
    assert_eq!(result["stop"]["reason"], "end_turn");
    assert_eq!(result["text"], "The answer is 42.");
    assert_eq!(result["usage"]["input_tokens"], 250);
    assert!((result["cost_usd"].as_f64().expect("cost") - 0.00028).abs() < 1e-12);

    let reqs = server.requests();
    assert_eq!(reqs.len(), 2);
    let first = reqs[0].json();
    assert_eq!(first["model"], "test-model");
    assert!(
        first["messages"][0]["content"]
            .as_str()
            .expect("system")
            .contains("Workspace root:")
    );
    assert_eq!(first["messages"][1]["content"], "what is the answer?");
    let tool_msg = &reqs[1].json()["messages"][3];
    assert_eq!(tool_msg["role"], "tool");
    assert!(
        tool_msg["content"]
            .as_str()
            .expect("content")
            .contains("The answer is 42.")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn exec_text_mode_prints_answer_on_stdout_and_status_on_stderr() {
    let server = FakeServer::start_model_api(vec![Reply::sse(TOOL_CALL), Reply::sse(ANSWER)])
        .await
        .expect("server");
    let fx = fixture(&server.url, "");
    let out = smith(&fx.work, &fx.user, &["exec", "what is the answer?"]).await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "The answer is 42."
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("fake/test-model"), "{stderr}");
    assert!(stderr.contains("· Read README.md"), "{stderr}");
    assert!(
        stderr.contains("finished · 2 turns · 1 tool calls"),
        "{stderr}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn exec_exit_code_3_on_limit() {
    let server = FakeServer::start_model_api(vec![Reply::sse(TOOL_CALL)])
        .await
        .expect("server");
    let fx = fixture(&server.url, "[limits]\nmax_turns = 1");
    let out = smith(&fx.work, &fx.user, &["exec", "--json", "go"]).await;
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let last: Value = serde_json::from_str(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .last()
            .expect("line"),
    )
    .expect("json");
    assert_eq!(
        last["stop"],
        serde_json::json!({"reason": "limit_reached", "limit": "max_turns"})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn exec_reports_provider_errors_and_missing_model() {
    let server = FakeServer::start_model_api(vec![Reply::status(
        404,
        "{\"error\":{\"message\":\"model not found\"}}",
    )])
    .await
    .expect("server");
    let fx = fixture(&server.url, "");
    let out = smith(&fx.work, &fx.user, &["exec", "hi"]).await;
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("HTTP 404") && stderr.contains("model not found"),
        "{stderr}"
    );

    fs::write(fx.user.join("config.toml"), "").expect("write");
    let out = smith(&fx.work, &fx.user, &["exec", "hi"]).await;
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("no model is set up yet") && stderr.contains("run `smith` in a terminal"),
        "says how to set one up: {stderr}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn exec_reports_ignored_untrusted_project_settings() {
    let server = FakeServer::start_model_api(vec![Reply::sse(ANSWER)])
        .await
        .expect("server");
    let fx = fixture(&server.url, "");
    fs::create_dir_all(fx.work.join(".agent-smith")).expect("mkdir");
    fs::write(
        fx.work.join(".agent-smith/config.toml"),
        "default_model = \"fake/other\"\napproval = \"auto\"\n",
    )
    .expect("write");
    let out = smith(&fx.work, &fx.user, &["exec", "hi"]).await;
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("ignored settings from the untrusted project config")
            && stderr.contains("default_model")
            && stderr.contains("smith trust"),
        "{stderr}"
    );
    assert!(
        stderr.contains("fake/test-model"),
        "the user's model is used: {stderr}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn exec_warns_when_the_workspace_is_the_home_directory() {
    let server = FakeServer::start_model_api(vec![Reply::sse(ANSWER), Reply::sse(ANSWER)])
        .await
        .expect("server");
    let fx = fixture(&server.url, "");
    let home = fx.user.parent().expect("parent").join("home");
    fs::create_dir_all(&home).expect("mkdir");
    let run = |cwd: PathBuf| {
        let (user, home) = (fx.user.clone(), home.clone());
        tokio::task::spawn_blocking(move || {
            Command::new(env!("CARGO_BIN_EXE_smith"))
                .args(["exec", "hi"])
                .current_dir(cwd)
                .env("AGENT_SMITH_STATE_DIR", user.join("state"))
                .env("AGENT_SMITH_CONFIG_DIR", user)
                .env("HOME", &home)
                .env("USERPROFILE", home) // the home directory on Windows
                .env_remove("AGENT_SMITH_MODEL")
                .env_remove("AGENT_SMITH_APPROVAL")
                .output()
                .expect("run smith")
        })
    };

    let out = run(home.clone()).await.expect("join");
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("the workspace is your home directory") && stderr.contains("-C <project>"),
        "{stderr}"
    );

    let out = run(fx.work.clone()).await.expect("join");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("warning: the workspace"),
        "a project: {stderr}"
    );
}

/// One streamed tool call, with the arguments encoded the way providers send them.
fn tool_call(id: &str, name: &str, args: &Value) -> String {
    let chunk = serde_json::json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": id,
        "function": {"name": name, "arguments": args.to_string()}}]}, "finish_reason": "tool_calls"}]});
    format!(
        "data: {chunk}\n\ndata: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":100,\"completion_tokens\":10}}}}\n\ndata: [DONE]\n\n"
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn edits_need_approval_and_can_be_undone() {
    let read = serde_json::json!({"path": "README.md"});
    let edit = serde_json::json!({"path": "README.md", "old_string": "42", "new_string": "43"});
    let script = || {
        [
            Reply::sse(&tool_call("c1", "read_file", &read)),
            Reply::sse(&tool_call("c2", "edit_file", &edit)),
            Reply::sse(ANSWER),
        ]
    };
    let server = FakeServer::start_model_api([script(), script()].concat())
        .await
        .expect("server");
    let fx = fixture(&server.url, "");
    let readme = || fs::read_to_string(fx.work.join("README.md")).expect("read");

    // Ask mode with nobody to ask: the edit is refused and the file is unchanged.
    let out = smith(&fx.work, &fx.user, &["exec", "change it"]).await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(readme(), "The answer is 42.\n");

    let out = smith(
        &fx.work,
        &fx.user,
        &["--approval", "auto-edit", "exec", "change it"],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(readme(), "The answer is 43.\n");

    let out = smith(&fx.work, &fx.user, &["undo", "--list"]).await;
    let listed = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(
        listed.contains("change it") && listed.contains("changed README.md"),
        "{listed}"
    );

    let out = smith(&fx.work, &fx.user, &["undo"]).await;
    let undone = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(undone.contains("restored README.md"), "{undone}");
    assert_eq!(readme(), "The answer is 42.\n");

    let out = smith(&fx.work, &fx.user, &["undo"]).await;
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Nothing to undo"),
        "{out:?}"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn commands_run_when_a_rule_allows_them_and_are_refused_otherwise() {
    let allowed = serde_json::json!({"command": "echo hello from $0 && ls"});
    let other = serde_json::json!({"command": "touch made-it"});
    let server = FakeServer::start_model_api(vec![
        Reply::sse(&tool_call("c1", "shell", &allowed)),
        Reply::sse(&tool_call("c2", "shell", &other)),
        Reply::sse(ANSWER),
    ])
    .await
    .expect("server");
    let fx = fixture(
        &server.url,
        "[policy.commands]\nallow = [[\"echo\"], [\"ls\"]]\n",
    );
    let out = smith(&fx.work, &fx.user, &["exec", "--json", "go"]).await;
    assert!(out.status.success(), "{out:?}");
    let results: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["type"] == "tool_result")
        .collect();
    assert_eq!(results.len(), 2, "{results:?}");
    let first = results[0]["output"].as_str().unwrap_or_default();
    assert!(
        first.contains("hello from")
            && first.contains("README.md")
            && first.ends_with("[exit code 0]"),
        "{first}"
    );
    let second = results[1]["output"].as_str().unwrap_or_default();
    assert!(second.contains("not approved"), "{second}");
    assert!(!fx.work.join("made-it").exists());

    // Both calls, and what was decided, are in the audit log.
    let audit = smith(&fx.work, &fx.user, &["audit", "--json"]).await;
    assert!(audit.status.success(), "{audit:?}");
    let entries: Vec<Value> = String::from_utf8_lossy(&audit.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).expect("json line"))
        .collect();
    let events: Vec<(&str, &str, Option<&str>)> = entries
        .iter()
        .map(|e| {
            (
                e["call"].as_str().unwrap_or_default(),
                e["event"].as_str().unwrap_or_default(),
                e["decision"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        events,
        vec![
            ("c1", "decision", Some("allow")),
            ("c1", "result", None),
            ("c2", "decision", Some("ask")),
        ],
        "{entries:?}"
    );
    assert_eq!(entries[0]["input"], allowed);
    assert_eq!(entries[1]["ok"], true);
    assert_eq!(entries[2]["approved"], false);
    let text = smith(&fx.work, &fx.user, &["audit"]).await;
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.contains("rejected") && text.contains("touch made-it"),
        "{text}"
    );
}

/// A configured MCP server starts in the sandbox: its tool runs without asking in auto mode, can't read a
/// denied file, and the call is audited.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn mcp_server_tools_run_sandboxed_and_audited() {
    // Outside the temp dir, which the sandbox lets commands read and write.
    let secrets = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let secrets_dir = dunce::canonicalize(secrets.path()).expect("canonical");
    let key = secrets_dir.join("id_test");
    fs::write(&key, "PRIVATE-MCP-KEY-7c1e").expect("write");
    // A copy in the temp dir, which the sandbox can always read (Landlock rules don't attach to files on some
    // shared filesystems, such as Docker Desktop's mounts of macOS folders).
    let scripts = tempfile::tempdir().expect("tempdir");
    let script = dunce::canonicalize(scripts.path())
        .expect("canonical")
        .join("fake-server.sh");
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../smith-mcp/tests/fake-server.sh"),
        &script,
    )
    .expect("copy the fake server");

    let server = FakeServer::start_model_api(vec![
        Reply::sse(&tool_call("m1", "fake__read", &serde_json::json!({}))),
        Reply::sse(ANSWER),
    ])
    .await
    .expect("server");
    let fx = fixture(
        &server.url,
        &format!(
            "approval = \"auto\"\n[policy.paths]\nread_deny = [\"{}/**\"]\n\
             [mcp_servers.fake]\ncommand = \"bash\"\nargs = [\"{}\"]\nenv = {{ FAKE_PATH = \"{}\" }}\n",
            secrets_dir.display(),
            script.display(),
            key.display()
        ),
    );
    let out = smith(&fx.work, &fx.user, &["exec", "--json", "go"]).await;
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.contains("no OS sandbox is available") {
        eprintln!("skipping: no sandbox here");
        return;
    }
    assert!(out.status.success(), "{out:?}");
    assert!(stderr.contains("mcp server fake (fake 1.0)"), "{stderr}");
    let result: Value = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["type"] == "tool_result")
        .expect("a tool result");
    let output = result["output"].as_str().unwrap_or_default();
    assert!(
        output.starts_with("read: "),
        "the tool ran without asking: {output}"
    );
    assert!(
        !output.contains("PRIVATE-MCP-KEY"),
        "the sandbox kept the server out: {output}"
    );

    let audit = smith(&fx.work, &fx.user, &["audit", "--json"]).await;
    let first: Value = serde_json::from_str(
        String::from_utf8_lossy(&audit.stdout)
            .lines()
            .next()
            .expect("an entry"),
    )
    .expect("json");
    assert_eq!(first["tool"], "fake__read");
    assert_eq!(first["decision"], "allow");
    assert_eq!(first["reason"], "auto mode, sandboxed");
}

/// Remote MCP servers: a tool of a server set to `auto_approve` runs without asking in auto mode; another
/// server's tool still asks (and `exec`, with no one to ask, refuses it). Both are audited.
#[tokio::test(flavor = "multi_thread")]
async fn remote_mcp_tools_ask_unless_the_server_is_auto_approved() {
    let init = |name: &str| {
        Reply::status(
            200,
            &serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": name, "version": "1"},
            }})
            .to_string(),
        )
    };
    let tools = Reply::status(
        200,
        &serde_json::json!({"jsonrpc": "2.0", "id": 2, "result": {"tools": [
            {"name": "echo", "description": "Echoes", "inputSchema": {"type": "object"}},
        ]}})
        .to_string(),
    );
    let trusted = FakeServer::start_model_api(vec![
        init("trusted"),
        Reply::status(202, ""),
        tools.clone(),
        Reply::status(
            200,
            &serde_json::json!({"jsonrpc": "2.0", "id": 3, "result": {
                "content": [{"type": "text", "text": "echoed remotely"}],
            }})
            .to_string(),
        ),
    ])
    .await
    .expect("server");
    let asks = FakeServer::start_model_api(vec![init("asks"), Reply::status(202, ""), tools])
        .await
        .expect("server");
    let model = FakeServer::start_model_api(vec![
        Reply::sse(&tool_call("m1", "trusted__echo", &serde_json::json!({}))),
        Reply::sse(&tool_call("m2", "asks__echo", &serde_json::json!({}))),
        Reply::sse(ANSWER),
    ])
    .await
    .expect("server");
    let fx = fixture(
        &model.url,
        &format!(
            "approval = \"auto\"\n\
             [mcp_servers.trusted]\nurl = \"{}/mcp\"\nauto_approve = true\nheaders = {{ X-Api-Key = \"k3y\" }}\n\
             [mcp_servers.asks]\nurl = \"{}/mcp\"\n",
            trusted.url, asks.url
        ),
    );
    let out = smith(&fx.work, &fx.user, &["exec", "--json", "go"]).await;
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(
            "mcp server trusted (trusted 1): 1 tool(s), remote, runs without asking in auto mode"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains("mcp server asks (asks 1): 1 tool(s), remote, asks before each call"),
        "{stderr}"
    );
    let results: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["type"] == "tool_result")
        .collect();
    assert_eq!(results.len(), 2, "{results:?}");
    assert_eq!(results[0]["output"], "echoed remotely");
    assert_eq!(trusted.requests()[3].header("x-api-key"), Some("k3y"));
    assert_eq!(
        asks.requests().len(),
        3,
        "the refused call never reached the server"
    );

    let audit = smith(&fx.work, &fx.user, &["audit", "--json"]).await;
    let decisions: Vec<Value> = String::from_utf8_lossy(&audit.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v.get("decision").is_some())
        .collect();
    assert_eq!(decisions.len(), 2, "{decisions:?}");
    assert_eq!(decisions[0]["tool"], "trusted__echo");
    assert_eq!(decisions[0]["decision"], "allow");
    assert_eq!(
        decisions[0]["reason"],
        "auto mode, and the server is set to auto_approve"
    );
    assert_eq!(decisions[1]["tool"], "asks__echo");
    assert_eq!(decisions[1]["decision"], "ask");
    assert_eq!(decisions[1]["approved"], false);
}

/// With `tool_loading = "lazy"`, MCP tools are left out of requests until `tool_search` loads them.
#[tokio::test(flavor = "multi_thread")]
async fn lazy_mcp_tools_load_through_tool_search() {
    let mcp = FakeServer::start_model_api(vec![
        Reply::status(
            200,
            &serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "tracker", "version": "1"},
            }})
            .to_string(),
        ),
        Reply::status(202, ""),
        Reply::status(
            200,
            &serde_json::json!({"jsonrpc": "2.0", "id": 2, "result": {"tools": [
                {"name": "create_issue", "description": "Opens an issue", "inputSchema": {"type": "object"}},
            ]}})
            .to_string(),
        ),
    ])
    .await
    .expect("server");
    let model = FakeServer::start_model_api(vec![
        Reply::sse(&tool_call(
            "s1",
            "tool_search",
            &serde_json::json!({"query": "issue"}),
        )),
        Reply::sse(ANSWER),
    ])
    .await
    .expect("server");
    let fx = fixture(
        &model.url,
        &format!(
            "[mcp]\ntool_loading = \"lazy\"\n[mcp_servers.tracker]\nurl = \"{}/mcp\"\n",
            mcp.url
        ),
    );
    let out = smith(&fx.work, &fx.user, &["exec", "--json", "go"]).await;
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("mcp: 1 tool(s) load on demand"), "{stderr}");
    let offered = |i: usize| -> Vec<String> {
        model.requests()[i].json()["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["function"]["name"].as_str().map(str::to_owned))
            .collect()
    };
    let first = offered(0);
    assert!(first.contains(&"tool_search".to_owned()), "{first:?}");
    assert!(
        !first.contains(&"tracker__create_issue".to_owned()),
        "{first:?}"
    );
    assert!(offered(1).contains(&"tracker__create_issue".to_owned()));
}

fn answer(text: &str) -> String {
    format!(
        "data: {}\n\ndata: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":10,\"completion_tokens\":5}}}}\n\ndata: [DONE]\n\n",
        serde_json::json!({"choices": [{"delta": {"content": text}, "finish_reason": "stop"}]})
    )
}

/// `--goal --until`: the check passing meets the goal (exit 0); the model saying it's blocked ends it with 5.
#[tokio::test(flavor = "multi_thread")]
async fn exec_goal_runs_until_the_check_passes_or_the_model_is_blocked() {
    let server = FakeServer::start_model_api(vec![Reply::sse(&answer("did it"))])
        .await
        .expect("server");
    let fx = fixture(&server.url, "");
    let out = smith(
        &fx.work,
        &fx.user,
        &[
            "exec", "--json", "--goal", "--until", "exit 0", "make", "it", "pass",
        ],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    let lines: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let last = lines.last().expect("result");
    assert_eq!(last["goal"]["outcome"], "met", "{last}");
    assert_eq!(last["goal"]["rounds"], 1);
    assert!(
        lines
            .iter()
            .any(|l| l["type"] == "tool_call" && l["title"] == "goal check: exit 0"),
        "{lines:?}"
    );

    let server = FakeServer::start_model_api(vec![Reply::sse(&answer(
        "I need the API key.\n\nGOAL: BLOCKED: needs your API key",
    ))])
    .await
    .expect("server");
    let fx = fixture(&server.url, "");
    let out = smith(&fx.work, &fx.user, &["exec", "--goal", "ship", "it"]).await;
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("goal blocked: needs your API key"),
        "{stderr}"
    );
}

/// `smith exec "/name args"` runs a custom command's prompt: the project's, or the user's from
/// `<config>/commands`.
#[tokio::test(flavor = "multi_thread")]
async fn exec_runs_custom_commands() {
    let server = FakeServer::start_model_api(vec![Reply::sse(ANSWER), Reply::sse(ANSWER)])
        .await
        .expect("server");
    let fx = fixture(&server.url, "");
    let project = fx.work.join(".agent-smith/commands");
    fs::create_dir_all(&project).expect("mkdir");
    fs::write(project.join("greet.md"), "Say hello to $ARGUMENTS.").expect("write");
    fs::create_dir_all(fx.user.join("commands/team")).expect("mkdir");
    fs::write(
        fx.user.join("commands/team/standup.md"),
        "Summarise yesterday's commits.",
    )
    .expect("write");

    let out = smith(&fx.work, &fx.user, &["exec", "/greet", "the", "team"]).await;
    assert!(out.status.success(), "{out:?}");
    let out = smith(&fx.work, &fx.user, &["exec", "/team:standup"]).await;
    assert!(out.status.success(), "{out:?}");
    let last_user = |n: usize| {
        let body = server.requests()[n].json();
        body["messages"]
            .as_array()
            .and_then(|m| m.last())
            .map(|m| m["content"].clone())
            .unwrap_or_default()
    };
    assert_eq!(last_user(0), "Say hello to the team.");
    assert_eq!(last_user(1), "Summarise yesterday's commits.");
}

/// `web_search` is there once a service is configured. It asks like a fetch, so nobody to ask means no search, and
/// runs when the service's host is allowed.
#[tokio::test(flavor = "multi_thread")]
async fn web_search_goes_to_the_configured_service_when_allowed() {
    let search = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"web_search\",\"arguments\":\"{\\\"query\\\":\\\"rust news\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    for allowed in [true, false] {
        let results = r#"{"results":[{"title":"Found","url":"https://a.example/","content":"x"}]}"#;
        let service = FakeServer::start(vec![Reply::status(200, results)])
            .await
            .expect("service");
        let server = FakeServer::start_model_api(vec![Reply::sse(search), Reply::sse(ANSWER)])
            .await
            .expect("server");
        let allow = if allowed {
            "[policy.web]\nallow = [\"127.0.0.1\"]\n"
        } else {
            ""
        };
        let config = format!(
            "[web_search]\nprovider = \"searxng\"\nurl = \"{}\"\n{allow}",
            service.url
        );
        let fx = fixture(&server.url, &config);
        let out = smith(&fx.work, &fx.user, &["exec", "search"]).await;
        assert!(out.status.success(), "{out:?}");
        let requests = server.requests();
        let tools = requests[0].json()["tools"].to_string();
        assert!(tools.contains("web_search"), "{tools}");
        let result = requests[1].json()["messages"].to_string();
        assert_eq!(result.contains("1. Found"), allowed, "{result}");
        assert_eq!(service.requests().len(), usize::from(allowed));
    }
}

/// A server's prompt runs by name, filled in by the server in its sandbox; a missing argument stops before any model
/// call.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn exec_runs_a_servers_prompt() {
    let server = FakeServer::start_model_api(vec![Reply::sse(ANSWER)])
        .await
        .expect("server");
    let fx = fixture(
        &server.url,
        "[mcp_servers.fake]\ncommand = \"bash\"\nargs = [\"server.sh\"]\nenv = { FAKE_CAPS = \"prompts\" }\n",
    );
    let script = include_str!("../../smith-mcp/tests/fake-server.sh");
    fs::write(fx.work.join("server.sh"), script).expect("write");
    let out = smith(&fx.work, &fx.user, &["exec", "/fake:greet"]).await;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && stderr.contains("needs `who`"),
        "{stderr}"
    );
    assert!(server.requests().is_empty());
    let out = smith(&fx.work, &fx.user, &["exec", "/fake:greet", "Ann"]).await;
    assert!(out.status.success(), "{out:?}");
    let body = server.requests()[0].json();
    let sent = body["messages"].as_array().and_then(|m| m.last());
    let sent = sent.and_then(|m| m["content"].as_str()).unwrap_or_default();
    assert!(sent.ends_with("not me.\n\nGreet Ann."), "{sent}");
}

/// `echo made-$(echo it)`: a line the parser can't read, which shows whether it ran.
#[cfg(unix)]
const UNREADABLE: &str = concat!(
    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"shell\",\"arguments\":\"{\\\"command\\\":\\\"echo made-$(echo it) > made.txt\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: [DONE]\n\n",
);

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_level_lets_unreadable_lines_run_in_the_sandbox() {
    // Nobody can answer in `smith exec`, so what would ask is refused.
    for level in ["standard", "relaxed"] {
        let server = FakeServer::start_model_api(vec![Reply::sse(UNREADABLE), Reply::sse(ANSWER)])
            .await
            .expect("server");
        let fx = fixture(&server.url, "approval = \"auto\"\n");
        let out = smith(&fx.work, &fx.user, &["trust", "--level", level]).await;
        assert!(out.status.success(), "{out:?}");
        let out = smith(&fx.work, &fx.user, &["exec", "make it"]).await;
        let stderr = String::from_utf8_lossy(&out.stderr);
        if level == "relaxed" && stderr.contains("no OS sandbox is available") {
            assert!(
                std::env::var_os("SMITH_REQUIRE_SANDBOX").is_none_or(|v| v.is_empty()),
                "{stderr}"
            );
            return;
        }
        let made = fs::read_to_string(fx.work.join("made.txt")).ok();
        let audit = smith(&fx.work, &fx.user, &["audit"]).await;
        let audit = String::from_utf8_lossy(&audit.stdout).into_owned();
        if level == "relaxed" {
            assert_eq!(made.as_deref(), Some("made-it\n"), "{out:?}");
            assert!(stderr.contains("level is relaxed"), "{stderr}");
            assert!(audit.contains("[relaxed]"), "{audit}");
        } else {
            assert_eq!(made, None, "{out:?}");
            assert!(!audit.contains("[standard]"), "{audit}");
        }
    }
}

const PLAN_ANSWER: &str = concat!(
    "data: {\"type\":\"response.output_text.delta\",\"item_id\":\"m\",\"delta\":\"The answer is 42.\"}\n\n",
    "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":3,\"output_tokens\":1}}}\n\n",
);

/// Runs smith with the stand-in for OpenAI at `openai`.
async fn smith_on_plan(fx: &Fx, openai: &str, ci: Option<&str>, args: &[&str]) -> Output {
    let (work, user, openai) = (fx.work.clone(), fx.user.clone(), openai.to_owned());
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let ci = ci.map(str::to_owned);
    tokio::task::spawn_blocking(move || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_smith"));
        command
            .args(&args)
            .current_dir(work)
            .env("AGENT_SMITH_STATE_DIR", user.join("state"))
            .env("AGENT_SMITH_CONFIG_DIR", user)
            .env("SMITH_TEST_CHATGPT_URL", openai)
            .env("OPENAI_API_KEY", "sk-must-not-be-used")
            .env_remove("AGENT_SMITH_MODEL")
            .env_remove("AGENT_SMITH_APPROVAL")
            .env_remove("CI");
        if let Some(ci) = ci {
            command.env("CI", ci);
        }
        command.output().expect("run smith")
    })
    .await
    .expect("join")
}

/// What `smith login chatgpt` leaves behind.
fn sign_in(fx: &Fx) -> PathBuf {
    let auth = fx.user.join("state/auth");
    fs::create_dir_all(&auth).expect("mkdir");
    let file = auth.join("chatgpt.json");
    let record = serde_json::json!({
        "ext_agent_host_id": "urn:uuid:1", "client_id": "oaiapp_1",
        "tokens": {
            "issuer": "i", "subject": "s", "id_token": "id", "access_token": "access-0",
            "refresh_token": "refresh-0", "scope": "x", "saved_at": 0, "expires_at": 32503680000u64,
        },
    });
    fs::write(&file, record.to_string()).expect("write");
    file
}

#[tokio::test(flavor = "multi_thread")]
async fn exec_runs_on_a_chatgpt_plan_but_not_in_ci() {
    let limit = r#"{"error": {"code": "subscription_sharing_usage_limit_exceeded"}}"#;
    let server = FakeServer::start_model_api(vec![
        Reply::sse(PLAN_ANSWER),
        Reply::status(429, limit),
        Reply::status(200, ""),
    ])
    .await
    .expect("server");
    let fx = fixture(&server.url, "");
    let args = ["--model", "chatgpt/gpt-6.1-sol", "exec", "the answer?"];
    let ask = |ci| smith_on_plan(&fx, &server.url, ci, &args);
    let stderr = |out: &Output| String::from_utf8_lossy(&out.stderr).into_owned();

    let out = ask(None).await;
    assert!(
        stderr(&out).contains("aren't signed in"),
        "{}",
        stderr(&out)
    );
    let file = sign_in(&fx);
    let out = ask(Some("true")).await;
    assert!(!out.status.success());
    assert!(stderr(&out).contains("not for CI"), "{}", stderr(&out));
    assert!(server.requests().is_empty(), "nothing was sent");

    let out = ask(None).await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(String::from_utf8_lossy(&out.stdout).contains("The answer is 42."));
    assert!(stderr(&out).contains("using your ChatGPT plan"));
    assert!(!stderr(&out).contains('$'), "no cost: {}", stderr(&out));

    // At the limit it stops, rather than going on with the API key it could find.
    let out = ask(None).await;
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("usage limit"), "{}", stderr(&out));
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request.path, "/v1/responses");
        assert_eq!(request.header("authorization"), Some("Bearer access-0"));
    }

    let out = smith_on_plan(&fx, &server.url, None, &["logout"]).await;
    assert!(String::from_utf8_lossy(&out.stdout).contains("Signed out of ChatGPT."));
    assert!(server.requests()[2].body.contains("token=refresh-0"));
    assert!(
        !fs::read_to_string(file)
            .expect("file")
            .contains("refresh-0")
    );

    let out = smith_on_plan(&fx, &server.url, None, &["login"]).await;
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("needs a terminal"),
        "{}",
        stderr(&out)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_says_whether_the_plan_can_be_used() {
    let models = r#"{"models": [{"slug": "gpt-6.1-sol", "visibility": "list"}]}"#;
    let server = FakeServer::start_with(move |_| Reply::status(200, models))
        .await
        .expect("server");
    let fx = fixture(&server.url, "");
    let doctor = async |args: &[&str]| {
        let out = smith_on_plan(&fx, &server.url, None, args).await;
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let out = doctor(&["doctor", "--offline"]).await;
    assert!(out.contains("chatgpt: not signed in"), "{out}");
    sign_in(&fx);
    let out = doctor(&["doctor"]).await;
    assert!(
        out.contains("signed in with ChatGPT, 1 model(s) on your plan"),
        "{out}"
    );
}
