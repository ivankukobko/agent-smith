//! `smith login` and `smith logout`: using the user's ChatGPT plan instead of an API key.

use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use smith_config::Config;
use smith_oauth::chatgpt::{Account, ChatGpt, Endpoints, SignedOut, USAGE_URL};

/// What can be signed in to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Service {
    /// OpenAI's models on your ChatGPT plan.
    #[value(alias = "openai")]
    Chatgpt,
}

/// How long the user has to finish in the browser.
pub(crate) const BROWSER_WAIT: Duration = Duration::from_secs(300);

/// What the user is told before signing in: what smith gets, where it is kept, and what OpenAI gets.
pub(crate) const PRIVACY: &str = "\
Use OpenAI's models on your ChatGPT plan, without an API key. Signing in opens OpenAI's page in your browser.

Not every plan can be used this way. If yours can't, OpenAI's page says so and offers an upgrade; smith doesn't need \
one, and works with local models and API keys.

What smith gets: your name and email address, an id for your account, and permission to use your plan. It keeps them \
in a file on this machine that only you can read; agent-smith's developers get nothing.

What OpenAI gets: your prompts, and what the model needs to do the work, such as the files and command output it \
reads. ChatGPT's terms and your data settings there apply, and use counts towards your plan's limits.

To stop: `smith logout chatgpt`, or disconnect agent-smith in ChatGPT's settings.";

/// Said once, after signing in.
pub(crate) const FIRST_USE: &str = "You're using your ChatGPT plan";

/// The notice in a chat that uses the plan.
pub(crate) fn plan_notice() -> String {
    format!("using your ChatGPT plan; manage usage: {USAGE_URL}")
}

/// The ChatGPT sign-in of this machine's user.
pub(crate) fn client() -> Result<ChatGpt> {
    let Some(state) = crate::setup::state_dir() else {
        bail!("no state directory to keep the sign-in in (set HOME or AGENT_SMITH_STATE_DIR)");
    };
    Ok(ChatGpt::new(&state, endpoints())?)
}

/// OpenAI's addresses. Only a debug build takes others, for the tests, and only on this machine.
fn endpoints() -> Endpoints {
    #[cfg(debug_assertions)]
    if let Ok(url) = std::env::var("SMITH_TEST_CHATGPT_URL")
        && crate::models::is_loopback(&url)
    {
        return Endpoints::fake(&url);
    }
    Endpoints::default()
}

/// [`client`], for model requests. OpenAI's terms want the plan used from the user's own machine, with the sign-in
/// kept there, so not from a CI service, where the tokens would be a shared secret.
pub(crate) fn client_for_requests() -> Result<Arc<ChatGpt>> {
    if in_ci(std::env::var("CI").ok().as_deref()) {
        bail!(
            "a ChatGPT plan is for your own machine, not for CI (the CI variable is set); use an API key there"
        );
    }
    Ok(Arc::new(client()?))
}

fn in_ci(ci: Option<&str>) -> bool {
    ci.is_some_and(|v| !matches!(v.trim(), "" | "0" | "false"))
}

/// Whether `model` (`provider/model`) runs on the plan.
pub(crate) fn on_plan(config: &Config, model: &str) -> bool {
    model
        .split_once('/')
        .and_then(|(provider, _)| config.providers.get(provider))
        .is_some_and(smith_config::ProviderConfig::uses_chatgpt)
}

/// Patterns for the files that hold sign-ins: nothing the model runs may read them.
pub(crate) fn secret_paths(state: &Path) -> Vec<String> {
    let state = std::path::absolute(state).unwrap_or_else(|_| state.to_owned());
    let mut dirs = vec![state.clone()];
    // macOS matches the real path of a file, whatever links led to it.
    dirs.extend(
        dunce::canonicalize(&state)
            .ok()
            .filter(|real| *real != state),
    );
    dirs.iter()
        .flat_map(|dir| {
            let dir = smith_policy::literal_pattern(dir);
            [
                format!("{dir}/{}/**", smith_oauth::chatgpt::AUTH_DIR),
                format!("{dir}/mcp-auth.json"),
            ]
        })
        .collect()
}

pub(crate) fn login(out: &mut impl Write, service: Service) -> Result<()> {
    let Service::Chatgpt = service;
    if !(io::stdin().is_terminal() && io::stderr().is_terminal()) {
        bail!("signing in needs a terminal and a browser on this machine");
    }
    let client = client()?;
    eprintln!("{PRIVACY}\n");
    eprint!("Continue with ChatGPT? [Y/n] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    let read = io::stdin().read_line(&mut answer)?;
    if read == 0 || !matches!(answer.trim().to_lowercase().as_str(), "" | "y" | "yes") {
        bail!("not signed in");
    }
    let again = std::cell::Cell::new(false);
    let open = |url: &str| {
        if again.replace(true) {
            eprintln!("OpenAI didn't accept that sign-in, so smith is trying once more.");
        }
        eprintln!("\nOpening your browser. If it doesn't open, visit:\n\n  {url}\n");
        crate::open_browser(url);
    };
    let account = runtime()?.block_on(client.login(open, BROWSER_WAIT))?;
    writeln!(out, "Signed in{}. {FIRST_USE}.", as_whom(&account))?;
    writeln!(
        out,
        "Pick one of its models with /model in smith. Manage usage: {USAGE_URL}"
    )?;
    Ok(())
}

pub(crate) fn logout(out: &mut impl Write, service: Service) -> Result<()> {
    let Service::Chatgpt = service;
    let line = match runtime()?.block_on(client()?.logout())? {
        SignedOut::WasNot => "You weren't signed in with ChatGPT.".to_owned(),
        SignedOut::Confirmed => "Signed out of ChatGPT.".to_owned(),
        SignedOut::Unconfirmed(why) => format!(
            "Signed out on this machine, but OpenAI didn't confirm it ({why}). To be sure, disconnect agent-smith \
             in ChatGPT's settings."
        ),
    };
    writeln!(out, "{line}")?;
    Ok(())
}

/// " as <email>", when it is known.
pub(crate) fn as_whom(account: &Account) -> String {
    account
        .email
        .as_ref()
        .map_or_else(String::new, |email| format!(" as {email}"))
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("starting the async runtime")
        .map_err(|e| anyhow!(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_notice_warns_that_a_plan_may_not_do() {
        assert!(PRIVACY.contains("Not every plan can be used"));
    }

    #[test]
    fn ci_is_recognised() {
        for (value, ci) in [
            (Some("true"), true),
            (Some("1"), true),
            (Some("woodpecker"), true),
            (Some("false"), false),
            (Some("0"), false),
            (Some(""), false),
            (None, false),
        ] {
            assert_eq!(in_ci(value), ci, "{value:?}");
        }
    }

    #[test]
    fn the_sign_ins_are_denied_by_their_exact_paths() {
        let tmp = tempfile::tempdir().expect("tmp");
        let state = dunce::canonicalize(tmp.path()).expect("real").join("st[1]");
        let config = Config {
            policy: smith_config::PolicyConfig {
                paths: smith_config::PathRules {
                    read_deny: secret_paths(&state),
                    write_deny: Vec::new(),
                },
                ..Default::default()
            },
            ..Config::default()
        };
        let policy = smith_policy::Policy::new(&config, None).expect("policy");
        let denied = |p: &str| policy.paths().is_read_denied(&state.join(p));
        assert!(denied("auth/chatgpt.json"));
        assert!(denied("auth/chatgpt.json.1.2.tmp"));
        assert!(denied("mcp-auth.json"));
        assert!(!denied("worktrees/a/src/main.rs"));
    }
}
