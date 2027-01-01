//! Signing in through the browser (OAuth's authorization code flow, as a public client with PKCE).
//!
//! What every such sign-in needs is here: the listener the browser is sent back to ([`Callback`]), [`Pkce`] and
//! random values. MCP servers use it with their own discovery (`smith-mcp`); [`chatgpt`] is OpenAI's "Sign in with
//! ChatGPT".

use std::collections::BTreeMap;
use std::io;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use url::Url;

pub mod chatgpt;
mod id_token;

/// How long one connection to the listener may take to send its request.
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest request it reads.
const MAX_REQUEST: usize = 16 * 1024;

/// `bytes` random bytes, base64url.
pub fn random_token(bytes: usize) -> io::Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(random_bytes(bytes)?))
}

fn random_bytes(bytes: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf)
        .map_err(|e| io::Error::other(format!("no random numbers from the OS: {e}")))?;
    Ok(buf)
}

/// A PKCE pair (S256): the challenge goes to the authorization page, the verifier with the code. Whoever gets hold
/// of the code alone can't use it.
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

impl Pkce {
    pub fn new() -> io::Result<Self> {
        let verifier = random_token(32)?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        Ok(Self {
            verifier,
            challenge,
        })
    }
}

impl std::fmt::Debug for Pkce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pkce")
            .field("challenge", &self.challenge)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CallbackError {
    #[error("no sign-in arrived in time; run the login again")]
    TimedOut,
    #[error("sign-in failed: {detail}")]
    Refused {
        /// OAuth's error code, such as `access_denied`.
        error: String,
        detail: String,
    },
    #[error("sign-in redirect: {0}")]
    Io(#[from] io::Error),
}

/// Listens on 127.0.0.1 for the browser coming back from the authorization page.
#[derive(Debug)]
pub struct Callback {
    listener: TcpListener,
    path: &'static str,
    redirect_uri: String,
}

impl Callback {
    /// Listens on a free port, for `path`.
    pub async fn bind(path: &'static str) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        Ok(Self {
            listener,
            path,
            redirect_uri: format!("http://127.0.0.1:{port}{path}"),
        })
    }

    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// Waits for the redirect that carries `state`, and returns its parameters, `code` among them. Anything else
    /// that connects (a favicon, a page that guesses the port) is turned away and the wait goes on.
    pub async fn wait(
        &self,
        state: &str,
        timeout: Duration,
    ) -> Result<BTreeMap<String, String>, CallbackError> {
        let waiting = async {
            loop {
                let (stream, _) = self.listener.accept().await?;
                if let Some(result) = self.handle(stream, state).await {
                    return result;
                }
            }
        };
        tokio::time::timeout(timeout, waiting)
            .await
            .unwrap_or(Err(CallbackError::TimedOut))
    }

    /// One request: `None` if it wasn't the sign-in.
    async fn handle(
        &self,
        mut stream: TcpStream,
        state: &str,
    ) -> Option<Result<BTreeMap<String, String>, CallbackError>> {
        let mut buf = Vec::new();
        let read = async {
            let mut chunk = [0u8; 2048];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < MAX_REQUEST {
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
        };
        let _ = tokio::time::timeout(READ_TIMEOUT, read).await;
        let head = String::from_utf8_lossy(&buf).into_owned();
        let (status, text, result) = self.answer(&head, state);
        let body = format!(
            "<!doctype html><meta charset=utf-8><title>agent-smith</title><p style=\"font:16px sans-serif\">{text}</p>"
        );
        let reply = format!(
            "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = tokio::time::timeout(READ_TIMEOUT, async {
            stream.write_all(reply.as_bytes()).await?;
            stream.shutdown().await
        })
        .await;
        result
    }

    /// The status and text to answer the request `head` with, and the sign-in's outcome if it is one.
    #[allow(clippy::type_complexity)]
    fn answer(
        &self,
        head: &str,
        state: &str,
    ) -> (
        &'static str,
        &'static str,
        Option<Result<BTreeMap<String, String>, CallbackError>>,
    ) {
        const BAD: &str = "400 Bad Request";
        let mut words = head.split_whitespace();
        let method = words.next().unwrap_or("");
        let target = words.next().unwrap_or("/");
        if method != "GET" || !target.starts_with('/') {
            return (BAD, "Bad request.", None);
        }
        let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
            return (BAD, "Bad request.", None);
        };
        if url.path() != self.path {
            return ("404 Not Found", "Not found.", None);
        }
        let params: BTreeMap<String, String> = url.query_pairs().into_owned().collect();
        if params.get("state").map(String::as_str) != Some(state) {
            return (
                BAD,
                "This sign-in is not the one smith is waiting for.",
                None,
            );
        }
        if let Some(error) = params.get("error") {
            let refused = CallbackError::Refused {
                error: error.clone(),
                detail: params.get("error_description").unwrap_or(error).clone(),
            };
            return (
                "200 OK",
                "Sign-in failed. You can close this tab.",
                Some(Err(refused)),
            );
        }
        if params.get("code").is_none_or(String::is_empty) {
            return (BAD, "Missing authorization code.", None);
        }
        (
            "200 OK",
            "Signed in. You can close this tab and go back to the terminal.",
            Some(Ok(params)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_tokens_differ() {
        let a = random_token(32).expect("random");
        assert_eq!(a.len(), 43);
        assert_ne!(a, random_token(32).expect("random"));
    }

    #[test]
    fn the_verifier_is_not_printed() {
        let pkce = Pkce::new().expect("random");
        assert!(!format!("{pkce:?}").contains(&pkce.verifier));
    }

    async fn get(uri: &str) -> u16 {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client")
            .get(uri)
            .send()
            .await
            .expect("answered")
            .status()
            .as_u16()
    }

    #[tokio::test]
    async fn only_the_redirect_with_our_state_ends_the_wait() {
        let callback = Callback::bind("/callback").await.expect("bind");
        let uri = callback.redirect_uri().to_owned();
        let wait = callback.wait("s-1", Duration::from_secs(20));
        let visits = async {
            assert_eq!(get(&format!("{uri}?code=x&state=other")).await, 400);
            assert_eq!(get(&format!("{uri}/more?code=x&state=s-1")).await, 404);
            assert_eq!(get(&format!("{uri}?state=s-1")).await, 400);
            assert_eq!(get(&format!("{uri}?code=good&state=s-1")).await, 200);
        };
        let (params, ()) = tokio::join!(wait, visits);
        assert_eq!(params.expect("signed in")["code"], "good");
    }

    #[tokio::test]
    async fn a_refusal_and_silence_are_errors() {
        let callback = Callback::bind("/callback").await.expect("bind");
        let uri = format!("{}?error=access_denied&state=s-1", callback.redirect_uri());
        let (refused, _) = tokio::join!(callback.wait("s-1", Duration::from_secs(20)), get(&uri));
        assert!(
            matches!(refused, Err(CallbackError::Refused { error, .. }) if error == "access_denied")
        );
        assert!(matches!(
            callback.wait("s-1", Duration::from_millis(50)).await,
            Err(CallbackError::TimedOut)
        ));
    }
}
