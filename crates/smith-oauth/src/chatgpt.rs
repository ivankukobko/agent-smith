//! "Sign in with ChatGPT": using OpenAI's models on the user's own ChatGPT plan, without an API key.
//!
//! [`ChatGpt::login`] opens OpenAI's authorization page in the browser, trades the code it sends back for tokens and
//! checks who signed in. OpenAI gives each installation its own client id at the first sign-in; that id and the
//! installation's host id are kept for later ones, also after signing out.
//!
//! The tokens are in `<state>/auth/chatgpt.json` (0600), which the sandbox and the file tools can't read. They go to
//! OpenAI only: the addresses are fixed here, not taken from a config. Access tokens last an hour and each renewal
//! replaces the refresh token, so renewals take a lock file: two smiths renewing at once would use one refresh token
//! twice, and OpenAI would end the sign-in.
//!
//! Written from OpenAI's documentation. Their devkit is under a licence that smith's doesn't allow.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::id_token::{self, Expected};
use crate::{Callback, CallbackError, Pkce, random_bytes, random_token};

/// The directory in the state directory that sign-ins are kept in; nothing but smith may read it.
pub const AUTH_DIR: &str = "auth";
/// Where the user sees how much of the plan is used.
pub const USAGE_URL: &str = "https://chatgpt.com/settings/usage";
/// The command to sign in with, for messages.
pub const LOGIN_COMMAND: &str = "smith login chatgpt";

/// Tokens that expire sooner than this are renewed before use.
const EXPIRY_MARGIN_SECS: u64 = 60;
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// How long to wait for another smith that is renewing the tokens: as long as its request may take, and a bit.
const LOCK_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_ANSWER: usize = 1024 * 1024;

/// Stands for "no client id yet" at the first sign-in.
const NEW_CLIENT: &str = "dynamic_agent_client";
const AGENT_NAME: &str = "agent-smith";
/// Without it the access token can't be used for model requests.
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const RESOURCE: &str = "https://api.openai.com/v1";

/// OpenAI's addresses.
#[derive(Debug, Clone)]
pub struct Endpoints {
    issuer: String,
    authorize: String,
    token: String,
    revoke: String,
    jwks: String,
    /// The API that takes the access token.
    api: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self::at("https://auth.openai.com", RESOURCE)
    }
}

impl Endpoints {
    fn at(auth: &str, api: &str) -> Self {
        Self {
            issuer: auth.to_owned(),
            authorize: format!("{auth}/api/accounts/authorize"),
            token: format!("{auth}/api/accounts/oauth/token"),
            revoke: format!("{auth}/api/accounts/oauth/revoke"),
            jwks: format!("{auth}/.well-known/jwks.json"),
            api: api.to_owned(),
        }
    }

    /// A stand-in for OpenAI, for tests: everything at `url`.
    #[doc(hidden)]
    pub fn fake(url: &str) -> Self {
        Self::at(url, &format!("{url}/v1"))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The user has to sign in (again).
    #[error("{0}; sign in with `{LOGIN_COMMAND}`")]
    SignIn(String),
    #[error("couldn't reach OpenAI: {0}")]
    Network(String),
    /// OpenAI didn't take the code from the browser; another one may work.
    #[error("{0}")]
    CodeRefused(String),
    #[error("{0}")]
    Other(String),
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Other(e.to_string())
    }
}

/// Who is signed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub email: Option<String>,
}

/// What came of signing out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignedOut {
    WasNot,
    /// OpenAI ended the sign-in.
    Confirmed,
    /// The tokens are gone from this machine, but OpenAI didn't confirm that they no longer work.
    Unconfirmed(String),
}

/// What is kept between runs.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Record {
    /// This installation, as OpenAI knows it: made up before the first sign-in and kept.
    ext_agent_host_id: String,
    /// The client id OpenAI gave this installation.
    #[serde(skip_serializing_if = "Option::is_none")]
    client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tokens: Option<Tokens>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Tokens {
    issuer: String,
    subject: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    email: Option<String>,
    id_token: String,
    access_token: String,
    refresh_token: String,
    scope: String,
    /// Unix seconds.
    saved_at: u64,
    expires_at: u64,
}

impl Tokens {
    /// The access token, unless it is about to expire or is the one OpenAI just `refused`.
    fn usable(&self, refused: Option<&str>) -> Option<&str> {
        let fresh = self.expires_at > smith_util::now_secs().saturating_add(EXPIRY_MARGIN_SECS);
        (fresh && refused != Some(self.access_token.as_str())).then_some(&*self.access_token)
    }
}

/// The sign-in of this machine's user.
#[derive(Clone)]
pub struct ChatGpt {
    dir: PathBuf,
    endpoints: Endpoints,
    http: reqwest::Client,
    /// The wait before asking again to end a sign-in.
    retry_after: Duration,
}

impl std::fmt::Debug for ChatGpt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatGpt")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

impl ChatGpt {
    pub fn new(state_dir: &Path, endpoints: Endpoints) -> Result<Self, Error> {
        let http = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            // A redirect would carry the tokens somewhere else.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("agent-smith/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| Error::Other(format!("HTTP client: {e}")))?;
        Ok(Self {
            dir: state_dir.join(AUTH_DIR),
            endpoints,
            http,
            retry_after: Duration::from_secs(1),
        })
    }

    /// OpenAI's API, where the access token may go.
    pub fn api(&self) -> &str {
        &self.endpoints.api
    }

    /// The file the sign-in is kept in.
    pub fn path(&self) -> PathBuf {
        self.dir.join("chatgpt.json")
    }

    /// Who is signed in, as far as this machine knows.
    pub fn account(&self) -> Result<Option<Account>, Error> {
        Ok(self.load()?.tokens.map(|t| Account { email: t.email }))
    }

    fn load(&self) -> Result<Record, Error> {
        let path = self.path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Record::default()),
            Err(e) => return Err(Error::Other(format!("cannot read {}: {e}", path.display()))),
        };
        // Without serde's message, which can quote the file.
        serde_json::from_slice(&bytes).map_err(|_| {
            Error::Other(format!(
                "{} is damaged; delete it and sign in with `{LOGIN_COMMAND}`",
                path.display()
            ))
        })
    }

    fn save(&self, record: &Record) -> Result<(), Error> {
        let bytes = serde_json::to_vec_pretty(record).map_err(io::Error::other)?;
        let path = self.path();
        smith_util::private::write_atomic(&path, &bytes)
            .map_err(|e| Error::Other(format!("cannot save {}: {e}", path.display())))
    }

    /// [`Self::load`], away from the runtime's few worker threads.
    async fn read(&self) -> Result<Record, Error> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.load())
            .await
            .map_err(io::Error::other)?
    }

    /// [`Self::save`], likewise.
    async fn write(&self, record: &Record) -> Result<(), Error> {
        let (this, record) = (self.clone(), record.clone());
        tokio::task::spawn_blocking(move || this.save(&record))
            .await
            .map_err(io::Error::other)?
    }

    /// Waits for the other smiths that change the sign-in, and keeps them waiting until the file is dropped.
    async fn lock(&self) -> Result<File, Error> {
        fs::create_dir_all(&self.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))?;
        }
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(self.dir.join("chatgpt.lock"))?;
        let deadline = tokio::time::Instant::now() + LOCK_TIMEOUT;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::Error(e)) => return Err(e.into()),
                Err(TryLockError::WouldBlock) if tokio::time::Instant::now() >= deadline => {
                    return Err(Error::Other(
                        "another smith has been renewing the ChatGPT sign-in for too long".into(),
                    ));
                }
                Err(TryLockError::WouldBlock) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }

    /// Signs in through the browser: `open` is given the page's address, and the user has `wait` to finish there.
    /// An earlier sign-in stays in place unless this one succeeds.
    ///
    /// When OpenAI refuses the code, `open` is called once more: its documentation says to start over then, with the
    /// client id it just issued, which can happen at the first sign-in.
    pub async fn login(&self, open: impl Fn(&str), wait: Duration) -> Result<Account, Error> {
        match self.login_once(&open, wait).await {
            Err(Error::CodeRefused(_)) => self.login_once(&open, wait).await,
            done => done,
        }
    }

    async fn login_once(&self, open: &impl Fn(&str), wait: Duration) -> Result<Account, Error> {
        // Not locked while the user is in the browser: running sessions may need to renew the tokens meanwhile.
        let before = {
            let _lock = self.lock().await?;
            let mut record = self.read().await?;
            if record.ext_agent_host_id.is_empty() {
                record.ext_agent_host_id = host_id()?;
                self.write(&record).await?;
            }
            record
        };
        let callback = Callback::bind("/auth/callback")
            .await
            .map_err(|e| Error::Other(format!("cannot listen for the sign-in redirect: {e}")))?;
        let pkce = Pkce::new()?;
        let (state, nonce) = (random_token(32)?, random_token(32)?);
        let url = self.authorize_url(&before, callback.redirect_uri(), &pkce, &state, &nonce)?;
        open(url.as_str());
        let answer = callback.wait(&state, wait).await.map_err(|e| match e {
            CallbackError::Refused { error, .. } if error == "access_denied" => {
                Error::Other("you didn't allow the sign-in, so nothing was saved".into())
            }
            e => Error::Other(clean(&e.to_string())),
        })?;
        let client_id = issued_client_id(before.client_id.as_deref(), answer.get("client_id"))?;
        if before.client_id.is_none() {
            // Kept even if the rest fails: this installation is registered now.
            let _lock = self.lock().await?;
            let mut record = self.read().await?;
            record.client_id = Some(client_id.clone());
            self.write(&record).await?;
        }

        let code = answer.get("code").cloned().unwrap_or_default();
        let form = [
            ("grant_type", "authorization_code"),
            ("client_id", &client_id),
            ("code", &code),
            ("code_verifier", &pkce.verifier),
            ("redirect_uri", callback.redirect_uri()),
            ("resource", RESOURCE),
        ];
        let (status, body) = self.post_form(&self.endpoints.token, &form).await?;
        if status != 200 {
            let code = error_code(&body);
            let mut why = format!("HTTP {status}");
            for part in [code.clone(), error_description(&body)]
                .into_iter()
                .flatten()
            {
                why.push_str(", ");
                why.push_str(&part);
            }
            let refused = code.as_deref() == Some("invalid_grant");
            return Err(if refused {
                Error::CodeRefused
            } else {
                Error::Other
            }(format!(
                "OpenAI didn't complete the sign-in ({why})"
            )));
        }
        let scope = body["scope"]
            .as_str()
            .or_else(|| answer.get("scope").map(String::as_str))
            .unwrap_or_default();
        if !scope.split_whitespace().any(|s| s == PLAN_SCOPE) {
            return Err(Error::Other(
                "the sign-in doesn't let smith use your ChatGPT plan, so nothing was saved. Sign in again and \
                 allow it, or use an API key"
                    .into(),
            ));
        }
        let text = |key: &str| {
            body[key]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| Error::Other(format!("OpenAI's answer has no {key}")))
        };
        let id_token = text("id_token")?;
        let claims = id_token::verify(
            &id_token,
            &self.keys().await?,
            &Expected {
                issuer: &self.endpoints.issuer,
                audience: &client_id,
                nonce: &nonce,
                now: smith_util::now_secs(),
            },
        )
        .map_err(|e| Error::Other(format!("OpenAI's ID token doesn't check out: {e}")))?;
        let email = claims["email"].as_str().map(clean);
        let now = smith_util::now_secs();
        let tokens = Tokens {
            issuer: self.endpoints.issuer.clone(),
            subject: claims["sub"].as_str().unwrap_or_default().to_owned(),
            email: email.clone(),
            access_token: text("access_token")?,
            refresh_token: text("refresh_token")?,
            id_token,
            scope: scope.to_owned(),
            saved_at: now,
            expires_at: now.saturating_add(lifetime(&body)),
        };
        let _lock = self.lock().await?;
        let mut record = self.read().await?;
        record.ext_agent_host_id = before.ext_agent_host_id;
        record.client_id = Some(client_id);
        record.tokens = Some(tokens);
        self.write(&record).await?;
        Ok(Account { email })
    }

    fn authorize_url(
        &self,
        record: &Record,
        redirect_uri: &str,
        pkce: &Pkce,
        state: &str,
        nonce: &str,
    ) -> Result<Url, Error> {
        let mut url = Url::parse(&self.endpoints.authorize)
            .map_err(|e| Error::Other(format!("bad address: {e}")))?;
        let mut query = url.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("scope", SCOPES)
            .append_pair("resource", RESOURCE)
            .append_pair("state", state)
            .append_pair("nonce", nonce)
            .append_pair("code_challenge", &pkce.challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("ext_agent_host_id", &record.ext_agent_host_id);
        match &record.client_id {
            Some(id) => query.append_pair("client_id", id),
            None => query
                .append_pair("client_id", NEW_CLIENT)
                .append_pair("agent_name_hint", AGENT_NAME),
        };
        if let Some(tokens) = &record.tokens {
            query.append_pair("id_token_hint", &tokens.id_token);
        }
        drop(query);
        Ok(url)
    }

    /// An access token that works, as far as this machine knows. `refused`: the token OpenAI just answered 401 to,
    /// which is then not given out again. Renews the tokens when needed.
    pub async fn access_token(&self, refused: Option<&str>) -> Result<String, Error> {
        if let Some(tokens) = &self.read().await?.tokens
            && let Some(token) = tokens.usable(refused)
        {
            return Ok(token.to_owned());
        }
        // In a task of its own: a cancelled prompt must not stop this between OpenAI replacing the refresh token
        // and the new one being saved, which would end the sign-in.
        let (this, refused) = (self.clone(), refused.map(str::to_owned));
        tokio::spawn(async move { this.renew(refused.as_deref()).await })
            .await
            .map_err(io::Error::other)?
    }

    async fn renew(&self, refused: Option<&str>) -> Result<String, Error> {
        let _lock = self.lock().await?;
        // Another smith, or another chat of this one, may have renewed them while this waited.
        let mut record = self.read().await?;
        let (Some(tokens), Some(client_id)) = (&mut record.tokens, &record.client_id) else {
            return Err(Error::SignIn("you aren't signed in with ChatGPT".into()));
        };
        if let Some(token) = tokens.usable(refused) {
            return Ok(token.to_owned());
        }
        let form = [
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("refresh_token", &tokens.refresh_token),
            ("resource", RESOURCE),
        ];
        let (status, body) = self.post_form(&self.endpoints.token, &form).await?;
        if status == 200
            && let Some(access) = body["access_token"].as_str().filter(|t| !t.is_empty())
        {
            let access = access.to_owned();
            tokens.access_token.clone_from(&access);
            if let Some(refresh) = body["refresh_token"].as_str().filter(|t| !t.is_empty()) {
                tokens.refresh_token = refresh.to_owned();
            }
            tokens.saved_at = smith_util::now_secs();
            tokens.expires_at = tokens.saved_at.saturating_add(lifetime(&body));
            self.write(&record).await?;
            return Ok(access);
        }
        match error_code(&body).as_deref() {
            Some(
                "invalid_grant"
                | "invalid_refresh_token"
                | "token_expired"
                | "refresh_token_expired"
                | "refresh_token_invalidated"
                | "refresh_token_reused",
            ) => {
                record.tokens = None;
                self.write(&record).await?;
                Err(Error::SignIn("your ChatGPT sign-in has ended".into()))
            }
            Some("invalid_client") => Err(Error::Other(format!(
                "OpenAI no longer knows this installation of smith. Delete {} and sign in with `{LOGIN_COMMAND}`",
                self.path().display()
            ))),
            code => Err(Error::Other(format!(
                "OpenAI didn't renew the ChatGPT sign-in (HTTP {status}{}); try again in a moment",
                code.map_or_else(String::new, |c| format!(", {c}"))
            ))),
        }
    }

    /// Signs out: asks OpenAI to end the sign-in, and removes the tokens from this machine whatever it says.
    pub async fn logout(&self) -> Result<SignedOut, Error> {
        let _lock = self.lock().await?;
        let mut record = self.read().await?;
        let (Some(tokens), Some(client_id)) = (record.tokens.take(), record.client_id.clone())
        else {
            return Ok(SignedOut::WasNot);
        };
        let form = [
            ("token", &*tokens.refresh_token),
            ("token_type_hint", "refresh_token"),
            ("client_id", &client_id),
        ];
        let mut attempt = 0;
        let outcome = loop {
            let (again, why) = match self.post_form(&self.endpoints.revoke, &form).await {
                Ok((200, _)) => break SignedOut::Confirmed,
                Ok((status, _)) => (status >= 500, format!("HTTP {status}")),
                Err(e) => (true, e.to_string()),
            };
            attempt += 1;
            if !again || attempt == 3 {
                break SignedOut::Unconfirmed(why);
            }
            tokio::time::sleep(self.retry_after * attempt).await;
        };
        self.write(&record).await?;
        Ok(outcome)
    }

    /// The models the plan offers: (id, name).
    pub async fn models(&self) -> Result<Vec<(String, String)>, Error> {
        let url = format!("{}/models", self.endpoints.api);
        let token = self.access_token(None).await?;
        let (mut status, mut body) = self.get(&url, Some(&token)).await?;
        if status == 401 {
            let token = self.access_token(Some(&token)).await?;
            (status, body) = self.get(&url, Some(&token)).await?;
        }
        if status != 200 {
            let why = error_code(&body).and_then(|code| explain(&code, None));
            return Err(Error::Other(why.unwrap_or_else(|| {
                format!("OpenAI answered HTTP {status} when asked for your plan's models")
            })));
        }
        Ok(body["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| m["visibility"] == "list")
            .filter_map(|m| {
                let id = m["slug"].as_str()?;
                Some((
                    clean(id),
                    clean(m["display_name"].as_str().unwrap_or_default()),
                ))
            })
            .collect())
    }

    /// The keys OpenAI signs ID tokens with.
    async fn keys(&self) -> Result<Value, Error> {
        let (status, keys) = self.get(&self.endpoints.jwks, None).await?;
        if status == 200 {
            Ok(keys)
        } else {
            Err(Error::Other(format!(
                "OpenAI answered HTTP {status} when asked for its keys"
            )))
        }
    }

    async fn get(&self, url: &str, token: Option<&str>) -> Result<(u16, Value), Error> {
        let mut request = self.http.get(url);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        answer(request).await
    }

    async fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<(u16, Value), Error> {
        let body: String = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form)
            .finish();
        let request = self
            .http
            .post(url)
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(body);
        answer(request).await
    }
}

/// The status and JSON body (`null` when it isn't JSON) of what `request` gets back.
async fn answer(request: reqwest::RequestBuilder) -> Result<(u16, Value), Error> {
    let network = |e: reqwest::Error| {
        Error::Network(if e.is_timeout() {
            "it didn't answer in time".into()
        } else if e.is_connect() {
            "the connection failed; check the network".into()
        } else {
            e.without_url().to_string()
        })
    };
    let mut response = request.send().await.map_err(network)?;
    let status = response.status().as_u16();
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        if bytes.len() + chunk.len() > MAX_ANSWER {
            return Err(Error::Other("OpenAI's answer is too long".into()));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

/// The client id to use from now on: the saved one, or the one OpenAI issued at the first sign-in.
fn issued_client_id(saved: Option<&str>, returned: Option<&String>) -> Result<String, Error> {
    let returned = returned.map(String::as_str).filter(|id| !id.is_empty());
    match (saved, returned) {
        (Some(saved), None) => Ok(saved.to_owned()),
        (Some(saved), Some(returned)) if saved == returned => Ok(saved.to_owned()),
        (Some(_), Some(_)) => Err(Error::Other(
            "the sign-in came back for another installation, so nothing was saved".into(),
        )),
        (None, Some(id))
            if id != NEW_CLIENT && id.len() <= 200 && id.chars().all(|c| c.is_ascii_graphic()) =>
        {
            Ok(id.to_owned())
        }
        (None, _) => Err(Error::Other(
            "OpenAI didn't register this installation of smith; try signing in again".into(),
        )),
    }
}

/// How many seconds the access token in `body` lasts.
fn lifetime(body: &Value) -> u64 {
    body["expires_in"].as_u64().unwrap_or(3600)
}

/// A random UUID as a URN.
fn host_id() -> io::Result<String> {
    let mut b = random_bytes(16)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex = smith_util::hex_encode(&b);
    Ok(format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// Text from outside, safe for the terminal.
fn clean(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(300).collect()
}

/// The error code in an answer from OpenAI: `{"error": "code"}` or `{"error": {"code": "code"}}`.
pub fn error_code(body: &Value) -> Option<String> {
    let error = &body["error"];
    error
        .as_str()
        .or_else(|| error["code"].as_str())
        .map(clean)
        .filter(|c| !c.is_empty())
}

/// OpenAI's own words about an error, when it gives any.
fn error_description(body: &Value) -> Option<String> {
    body["error_description"]
        .as_str()
        .or_else(|| body["error"]["message"].as_str())
        .map(clean)
        .filter(|d| !d.is_empty())
}

/// What an error about the plan means and what to do, for the codes OpenAI documents. `param`: what the request had
/// that the plan doesn't support.
pub fn explain(code: &str, param: Option<&str>) -> Option<String> {
    Some(match code {
        "subscription_sharing_usage_limit_exceeded" => format!(
            "You've reached your ChatGPT plan's usage limit. See when it resets: {USAGE_URL}\nsmith doesn't switch \
             to an API key by itself; /model picks another model"
        ),
        "subscription_sharing_user_not_eligible" => {
            "your ChatGPT account can't be used for this (its plan, or your workspace's admin, doesn't allow it). \
             Signing in again won't change that; use an API key or another model"
                .into()
        }
        "subscription_sharing_usage_unavailable" | "subscription_sharing_user_unavailable" => {
            "OpenAI can't check your ChatGPT plan right now; try again in a few minutes".into()
        }
        "subscription_sharing_unsupported_capability" => format!(
            "a ChatGPT plan doesn't support something in this request{}; use an API key for it",
            param.map_or_else(String::new, |p| format!(" ({})", clean(p)))
        ),
        "subscription_sharing_route_not_supported" => {
            "OpenAI doesn't offer this on a ChatGPT plan; use an API key for it".into()
        }
        "subscription_sharing_invalid_user"
        | "chatpass_v2_scope_not_authorized"
        | "chatpass_v2_invalid_authorization_context" => format!(
            "OpenAI doesn't accept this ChatGPT sign-in any more; sign in with `{LOGIN_COMMAND}`"
        ),
        _ => return None,
    })
}

/// Whether waiting won't help with `code`, whatever the HTTP status says.
pub fn is_final(code: &str) -> bool {
    code == "subscription_sharing_usage_limit_exceeded"
}

#[cfg(test)]
mod tests;
