use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::{KeyPair, KeySize, PublicKeyComponents};
use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_SHA256};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::json;
use smith_testkit::{FakeServer, RecordedRequest, Reply};

use super::*;

const WAIT: Duration = Duration::from_secs(20);
const TOKEN: &str = "/api/accounts/oauth/token";
const REVOKE: &str = "/api/accounts/oauth/revoke";

fn key() -> &'static KeyPair {
    static KEY: OnceLock<KeyPair> = OnceLock::new();
    KEY.get_or_init(|| KeyPair::generate(KeySize::Rsa2048).expect("key"))
}

fn sign(header: &Value, claims: &Value, key: &KeyPair) -> String {
    let b64 = |v: &Value| URL_SAFE_NO_PAD.encode(v.to_string());
    let signed = format!("{}.{}", b64(header), b64(claims));
    let mut signature = vec![0; key.public_modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        signed.as_bytes(),
        &mut signature,
    )
    .expect("sign");
    format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature))
}

fn jwks() -> Value {
    let public = PublicKeyComponents::<Vec<u8>>::from(key().public_key());
    json!({"keys": [{
        "kid": "k1", "kty": "RSA", "alg": "RS256",
        "n": URL_SAFE_NO_PAD.encode(public.n),
        "e": URL_SAFE_NO_PAD.encode(public.e),
    }]})
}

fn form(request: &RecordedRequest) -> HashMap<String, String> {
    url::form_urlencoded::parse(request.body.as_bytes())
        .into_owned()
        .collect()
}

/// How the stand-in for OpenAI behaves.
#[derive(Clone)]
struct Behavior {
    /// Changes the ID token before it is signed.
    claims: fn(&mut Value),
    header: Value,
    scope: &'static str,
    revoke: u16,
    /// How many codes are refused before one is taken.
    refused_codes: usize,
    /// The error refreshes get.
    refresh_error: Option<&'static str>,
    refresh_delay: Duration,
}

impl Default for Behavior {
    fn default() -> Self {
        Self {
            claims: |_| {},
            header: json!({"alg": "RS256", "kid": "k1"}),
            scope: SCOPES,
            revoke: 200,
            refused_codes: 0,
            refresh_error: None,
            refresh_delay: Duration::ZERO,
        }
    }
}

struct Fx {
    tmp: tempfile::TempDir,
    server: FakeServer,
    nonce: Arc<Mutex<String>>,
}

impl Fx {
    async fn new(behavior: Behavior) -> Self {
        let nonce = Arc::new(Mutex::new(String::new()));
        let seen = nonce.clone();
        let refreshes = Mutex::new(0);
        let codes = Mutex::new(0);
        let server = FakeServer::start_with(move |request| match request.path.as_str() {
            "/.well-known/jwks.json" => Reply::status(200, &jwks().to_string()),
            "/v1/models" => Reply::status(
                200,
                &json!({"models": [
                    {"slug": "gpt-6.1-sol", "display_name": "GPT-6.1 Sol", "visibility": "list"},
                    {"slug": "internal", "display_name": "Internal", "visibility": "hide"},
                ]})
                .to_string(),
            ),
            REVOKE => Reply::status(behavior.revoke, ""),
            TOKEN if form(request)["grant_type"] == "refresh_token" => {
                if let Some(error) = behavior.refresh_error {
                    return Reply::status(400, &json!({"error": error}).to_string());
                }
                let mut n = refreshes.lock().expect("lock");
                *n += 1;
                Reply::status(
                    200,
                    &json!({
                        "access_token": format!("access-{n}"),
                        "refresh_token": format!("refresh-{n}"),
                        "expires_in": 3600,
                    })
                    .to_string(),
                )
                .delayed(behavior.refresh_delay)
            }
            TOKEN => {
                let mut codes = codes.lock().expect("lock");
                *codes += 1;
                if *codes <= behavior.refused_codes {
                    let error =
                        json!({"error": "invalid_grant", "error_description": "no such code"});
                    return Reply::status(400, &error.to_string());
                }
                let issuer = request
                    .header("host")
                    .map(|h| format!("http://{h}"))
                    .expect("host");
                let mut claims = json!({
                    "iss": issuer, "aud": "oaiapp_1", "sub": "user-1", "email": "me@example.com",
                    "nonce": *seen.lock().expect("lock"),
                    "exp": smith_util::now_secs() + 600,
                });
                (behavior.claims)(&mut claims);
                Reply::status(
                    200,
                    &json!({
                        "access_token": "access-0",
                        "refresh_token": "refresh-0",
                        "id_token": sign(&behavior.header, &claims, key()),
                        "expires_in": 3600,
                        "scope": behavior.scope,
                    })
                    .to_string(),
                )
            }
            _ => Reply::status(404, ""),
        })
        .await
        .expect("server");
        Self {
            tmp: tempfile::tempdir().expect("tmp"),
            server,
            nonce,
        }
    }

    fn client(&self) -> ChatGpt {
        let mut client =
            ChatGpt::new(self.tmp.path(), Endpoints::fake(&self.server.url)).expect("client");
        client.retry_after = Duration::from_millis(1);
        client
    }

    /// Signs in with a browser that is sent back with `answer` added to the redirect. Also returns the parameters
    /// the authorization page got.
    async fn login(&self, answer: &str) -> (Result<Account, Error>, HashMap<String, String>) {
        let asked = Mutex::new(HashMap::new());
        let open = |url: &str| {
            let url = Url::parse(url).expect("url");
            let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
            params["nonce"].clone_into(&mut self.nonce.lock().expect("lock"));
            let back = format!(
                "{}?state={}&{answer}",
                params["redirect_uri"], params["state"]
            );
            *asked.lock().expect("lock") = params;
            tokio::spawn(async move {
                let browser = reqwest::Client::builder().no_proxy().build();
                let _ = browser.expect("client").get(back).send().await;
            });
        };
        let result = self.client().login(open, WAIT).await;
        (result, asked.into_inner().expect("lock"))
    }

    async fn signed_in(behavior: Behavior) -> Self {
        let fx = Self::new(behavior).await;
        fx.login("code=c&client_id=oaiapp_1")
            .await
            .0
            .expect("signed in");
        fx
    }

    /// Makes the saved access token an old one.
    fn expire(&self) {
        let client = self.client();
        let mut record = client.load().expect("record");
        record.tokens.as_mut().expect("tokens").expires_at = 1;
        client.save(&record).expect("save");
    }

    fn requests(&self, path: &str) -> Vec<HashMap<String, String>> {
        let all = self.server.requests();
        all.iter().filter(|r| r.path == path).map(form).collect()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn signs_in_and_keeps_the_client_id_openai_gave() {
    let fx = Fx::new(Behavior::default()).await;
    let (account, asked) = fx.login("code=the-code&client_id=oaiapp_1").await;
    assert_eq!(
        account.expect("signed in").email.as_deref(),
        Some("me@example.com")
    );
    assert_eq!(asked["client_id"], "dynamic_agent_client");
    assert_eq!(asked["agent_name_hint"], "agent-smith");
    assert_eq!(asked["code_challenge_method"], "S256");
    assert!(asked["redirect_uri"].starts_with("http://127.0.0.1:"));
    assert!(asked["redirect_uri"].ends_with("/auth/callback"));
    assert!(asked["ext_agent_host_id"].starts_with("urn:uuid:"));
    assert!(!asked.contains_key("id_token_hint"));

    let exchange = &fx.requests(TOKEN)[0];
    assert_eq!(exchange["client_id"], "oaiapp_1");
    assert_eq!(exchange["code"], "the-code");
    assert_eq!(exchange["redirect_uri"], asked["redirect_uri"]);
    assert_eq!(exchange["resource"], "https://api.openai.com/v1");
    use sha2::{Digest, Sha256};
    assert_eq!(
        URL_SAFE_NO_PAD.encode(Sha256::digest(exchange["code_verifier"].as_bytes())),
        asked["code_challenge"]
    );

    // The next sign-in is for the same installation, and another one's answer is refused.
    let (again, asked_again) = fx.login("code=c").await;
    again.expect("signed in again");
    assert_eq!(asked_again["client_id"], "oaiapp_1");
    assert!(!asked_again.contains_key("agent_name_hint"));
    assert_eq!(asked_again["ext_agent_host_id"], asked["ext_agent_host_id"]);
    assert!(asked_again.contains_key("id_token_hint"));
    let (other, _) = fx.login("code=c&client_id=oaiapp_2").await;
    assert!(other.expect_err("refused").to_string().contains("another"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode(&fx.client().path()), 0o600);
        assert_eq!(mode(&fx.tmp.path().join(AUTH_DIR)), 0o700);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_id_token_that_does_not_check_out_saves_nothing() {
    let good = Behavior::default;
    let cases: [(&str, Behavior); 8] = [
        (
            "another sign-in",
            Behavior {
                claims: |c| c["nonce"] = json!("other"),
                ..good()
            },
        ),
        (
            "another app",
            Behavior {
                claims: |c| c["aud"] = json!("oaiapp_2"),
                ..good()
            },
        ),
        (
            "another app",
            Behavior {
                claims: |c| c["aud"] = json!(["oaiapp_1", "oaiapp_2"]),
                ..good()
            },
        ),
        (
            "another server",
            Behavior {
                claims: |c| c["iss"] = json!("https://evil.example"),
                ..good()
            },
        ),
        (
            "expired",
            Behavior {
                claims: |c| c["exp"] = json!(1000),
                ..good()
            },
        ),
        (
            "who signed in",
            Behavior {
                claims: |c| c["sub"] = json!(""),
                ..good()
            },
        ),
        (
            "not RS256",
            Behavior {
                header: json!({"alg": "none", "kid": "k1"}),
                ..good()
            },
        ),
        (
            "doesn't list",
            Behavior {
                header: json!({"alg": "RS256", "kid": "k2"}),
                ..good()
            },
        ),
    ];
    for (why, behavior) in cases {
        let fx = Fx::new(behavior).await;
        let (result, _) = fx.login("code=c&client_id=oaiapp_1").await;
        let error = result.expect_err(why).to_string();
        assert!(error.contains(why), "{why}: {error}");
        assert_eq!(fx.client().account().expect("record"), None, "{why}");
    }
}

#[test]
fn an_id_token_signed_by_someone_else_is_refused() {
    let other = KeyPair::generate(KeySize::Rsa2048).expect("key");
    let header = json!({"alg": "RS256", "kid": "k1"});
    let claims = json!({"iss": "i", "aud": "a", "nonce": "n", "sub": "s", "exp": 2000});
    let want = Expected {
        issuer: "i",
        audience: "a",
        nonce: "n",
        now: 1000,
    };
    let verify = |token: &str| id_token::verify(token, &jwks(), &want);
    assert!(verify(&sign(&header, &claims, key())).is_ok());
    let error = verify(&sign(&header, &claims, &other)).expect_err("refused");
    assert!(error.contains("signature"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_without_the_plan_or_the_users_consent_saves_nothing() {
    let fx = Fx::new(Behavior {
        scope: "openid profile email offline_access",
        ..Behavior::default()
    })
    .await;
    let (result, _) = fx.login("code=c&client_id=oaiapp_1").await;
    let error = result.expect_err("no plan").to_string();
    assert!(error.contains("doesn't let smith use"), "{error}");
    let (result, _) = fx.login("error=access_denied").await;
    let error = result.expect_err("denied").to_string();
    assert!(error.contains("didn't allow"), "{error}");
    assert_eq!(fx.client().account().expect("record"), None);

    // Without an id for this installation there is nothing to sign in with.
    let fx = Fx::new(Behavior::default()).await;
    for answer in ["code=c", "code=c&client_id=dynamic_agent_client"] {
        let (result, _) = fx.login(answer).await;
        let error = result.expect_err("no client id").to_string();
        assert!(error.contains("register"), "{error}");
    }
    assert!(fx.requests(TOKEN).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn smiths_that_need_a_new_token_at_once_renew_it_once() {
    let fx = Fx::signed_in(Behavior {
        refresh_delay: Duration::from_millis(100),
        ..Behavior::default()
    })
    .await;
    assert_eq!(
        fx.client().access_token(None).await.expect("token"),
        "access-0"
    );
    fx.expire();
    // Separate clients, as separate processes have: only the lock file is between them.
    let clients: Vec<ChatGpt> = (0..5).map(|_| fx.client()).collect();
    let asks: Vec<_> = clients
        .into_iter()
        .map(|c| tokio::spawn(async move { c.access_token(None).await }))
        .collect();
    for ask in asks {
        assert_eq!(ask.await.expect("join").expect("token"), "access-1");
    }
    // A token OpenAI refuses is replaced, once: whoever had the old one gets the new one.
    for _ in 0..2 {
        let token = fx.client().access_token(Some("access-1")).await;
        assert_eq!(token.expect("token"), "access-2");
    }
    let used: Vec<String> = fx
        .requests(TOKEN)
        .into_iter()
        .filter_map(|mut f| f.remove("refresh_token"))
        .collect();
    assert_eq!(used, ["refresh-0", "refresh-1"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_prompt_does_not_lose_the_renewed_tokens() {
    let fx = Fx::signed_in(Behavior {
        refresh_delay: Duration::from_millis(300),
        ..Behavior::default()
    })
    .await;
    fx.expire();
    let client = fx.client();
    let cut_off = tokio::time::timeout(Duration::from_millis(100), client.access_token(None)).await;
    assert!(cut_off.is_err(), "cancelled while OpenAI was answering");
    assert_eq!(client.access_token(None).await.expect("token"), "access-1");
    assert_eq!(fx.requests(TOKEN).len(), 2, "the sign-in and one renewal");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ended_sign_in_asks_for_a_new_one() {
    for (error, ended) in [("invalid_grant", true), ("temporarily_unavailable", false)] {
        let fx = Fx::signed_in(Behavior {
            refresh_error: Some(error),
            ..Behavior::default()
        })
        .await;
        fx.expire();
        let got = fx.client().access_token(None).await.expect_err("refused");
        assert_eq!(matches!(got, Error::SignIn(_)), ended, "{got}");
        assert_eq!(got.to_string().contains(LOGIN_COMMAND), ended, "{got}");
        let record = fx.client().load().expect("record");
        assert_eq!(record.tokens.is_none(), ended);
        assert_eq!(record.client_id.as_deref(), Some("oaiapp_1"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn signing_out_removes_the_tokens_even_if_openai_does_not_answer() {
    for (status, tries) in [(200, 1), (400, 1), (503, 3)] {
        let fx = Fx::signed_in(Behavior {
            revoke: status,
            ..Behavior::default()
        })
        .await;
        let out = fx.client().logout().await.expect("signed out");
        assert_eq!(out == SignedOut::Confirmed, status == 200, "{out:?}");
        let asked = fx.requests(REVOKE);
        assert_eq!(asked.len(), tries, "HTTP {status}");
        assert_eq!(asked[0]["token"], "refresh-0");
        let saved = fs::read_to_string(fx.client().path()).expect("file");
        assert!(!saved.contains("access-0") && !saved.contains("refresh-0"));
        assert!(saved.contains("oaiapp_1"), "the installation stays known");
        let out = fx.client().logout().await.expect("again");
        assert_eq!(out, SignedOut::WasNot);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_models_meant_to_be_listed_are() {
    let fx = Fx::signed_in(Behavior::default()).await;
    assert_eq!(
        fx.client().models().await.expect("models"),
        [("gpt-6.1-sol".to_owned(), "GPT-6.1 Sol".to_owned())]
    );
    let asked = fx.server.requests();
    let last = asked.last().expect("request");
    assert_eq!(last.header("authorization"), Some("Bearer access-0"));
}

#[test]
fn a_damaged_file_is_not_quoted() {
    let tmp = tempfile::tempdir().expect("tmp");
    let client = ChatGpt::new(tmp.path(), Endpoints::default()).expect("client");
    fs::create_dir(tmp.path().join(AUTH_DIR)).expect("mkdir");
    fs::write(client.path(), r#"{"tokens": "sk-secret"}"#).expect("write");
    let error = client.account().expect_err("damaged").to_string();
    assert!(
        error.contains("damaged") && !error.contains("sk-secret"),
        "{error}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_code_starts_over_once_with_the_new_client_id() {
    let refusing = |refused_codes| Behavior {
        refused_codes,
        ..Behavior::default()
    };
    let fx = Fx::new(refusing(1)).await;
    let (result, asked) = fx.login("code=c&client_id=oaiapp_1").await;
    result.expect("signed in the second time");
    assert_eq!(asked["client_id"], "oaiapp_1");
    assert!(!asked.contains_key("agent_name_hint"));
    let tries = fx.requests(TOKEN);
    assert_eq!(tries.len(), 2);
    assert_ne!(tries[0]["code_verifier"], tries[1]["code_verifier"]);

    let fx = Fx::new(refusing(9)).await;
    let (result, _) = fx.login("code=c&client_id=oaiapp_1").await;
    let error = result.expect_err("refused").to_string();
    assert!(error.contains("invalid_grant, no such code"), "{error}");
    assert_eq!(fx.requests(TOKEN).len(), 2, "not forever");
}
