//! A fake HTTP server that replays canned responses (SSE included) and records the requests it received.
//! Used to test provider adapters without network access or API keys.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

/// A canned response.
#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// Write the body in pieces of this many bytes, to exercise stream reassembly.
    pub chunk: Option<usize>,
    /// Wait this long before sending anything, to simulate a server that accepts the request and goes quiet.
    pub delay: Option<Duration>,
}

impl Reply {
    /// `200 OK` with an SSE body written in 7-byte pieces.
    pub fn sse(body: &str) -> Self {
        Self {
            status: 200,
            headers: vec![("content-type".into(), "text/event-stream".into())],
            body: body.to_owned(),
            chunk: Some(7),
            delay: None,
        }
    }

    pub fn status(status: u16, body: &str) -> Self {
        Self {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: body.to_owned(),
            chunk: None,
            delay: None,
        }
    }

    pub fn delayed(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }
}

#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    /// Header names are lower-cased.
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl RecordedRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

#[derive(Debug)]
pub struct FakeServer {
    /// `http://127.0.0.1:<port>`
    pub url: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    task: JoinHandle<()>,
}

impl FakeServer {
    /// Serves `replies` in order, one per connection; after they run out every request gets a 500. `{{url}}` in
    /// a reply's body or header values becomes the server's own URL.
    pub async fn start(replies: Vec<Reply>) -> std::io::Result<Self> {
        Self::serve(replies, false).await
    }

    /// A fake model API: like [`FakeServer::start`], but only POSTs (model requests) get the replies and are
    /// recorded; anything else, such as a client asking a local server what it has loaded, gets a 404.
    pub async fn start_model_api(replies: Vec<Reply>) -> std::io::Result<Self> {
        Self::serve(replies, true).await
    }

    /// Answers every request with what `handler` makes of it, for servers whose answers depend on the request.
    pub async fn start_with(
        handler: impl Fn(&RecordedRequest) -> Reply + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (recorded, handler) = (requests.clone(), Arc::new(handler));
        let task = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (recorded, handler) = (recorded.clone(), handler.clone());
                tokio::spawn(async move {
                    let Some(req) = read_request(&mut socket).await else {
                        return;
                    };
                    let reply = handler(&req);
                    if let Ok(mut r) = recorded.lock() {
                        r.push(req);
                    }
                    if let Some(delay) = reply.delay {
                        tokio::time::sleep(delay).await;
                    }
                    write_reply(socket, reply).await;
                });
            }
        });
        Ok(Self {
            url,
            requests,
            task,
        })
    }

    async fn serve(replies: Vec<Reply>, posts_only: bool) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(
            replies
                .into_iter()
                .map(|mut r| {
                    r.body = r.body.replace("{{url}}", &url);
                    for (_, value) in &mut r.headers {
                        *value = value.replace("{{url}}", &url);
                    }
                    r
                })
                .collect::<std::collections::VecDeque<_>>(),
        ));
        let recorded = requests.clone();
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let next = {
                    let replies = replies.clone();
                    move || {
                        replies
                            .lock()
                            .ok()
                            .and_then(|mut r| r.pop_front())
                            .unwrap_or_else(|| {
                                Reply::status(500, "{\"error\":\"no more canned replies\"}")
                            })
                    }
                };
                // In order of connection, unless only POSTs count (then in order of POSTs read).
                let early = (!posts_only).then(&next);
                let recorded = recorded.clone();
                tokio::spawn(async move {
                    let mut socket = socket;
                    let Some(req) = read_request(&mut socket).await else {
                        return;
                    };
                    let reply = match early {
                        Some(reply) => reply,
                        None if req.method != "POST" => {
                            write_reply(socket, Reply::status(404, "")).await;
                            return;
                        }
                        None => next(),
                    };
                    // Record before replying, so a test that has seen the response also sees the request.
                    if let Ok(mut r) = recorded.lock() {
                        r.push(req);
                    }
                    if let Some(delay) = reply.delay {
                        tokio::time::sleep(delay).await;
                    }
                    write_reply(socket, reply).await;
                });
            }
        });
        Ok(Self {
            url,
            requests,
            task,
        })
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().map(|r| r.clone()).unwrap_or_default()
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn read_request(socket: &mut TcpStream) -> Option<RecordedRequest> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next()?.split(' ');
    let method = request_line.next()?.to_owned();
    let path = request_line.next()?.to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let length: usize = headers
        .iter()
        .find(|(n, _)| n == "content-length")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let mut body = buf[header_end..].to_vec();
    while body.len() < length {
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Some(RecordedRequest {
        method,
        path,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

async fn write_reply(mut socket: TcpStream, reply: Reply) {
    let mut head = format!(
        "HTTP/1.1 {} X\r\ncontent-length: {}\r\nconnection: close\r\n",
        reply.status,
        reply.body.len()
    );
    for (n, v) in &reply.headers {
        head.push_str(&format!("{n}: {v}\r\n"));
    }
    head.push_str("\r\n");
    if socket.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    let bytes = reply.body.as_bytes();
    for piece in bytes.chunks(reply.chunk.unwrap_or(bytes.len().max(1))) {
        if socket.write_all(piece).await.is_err() || socket.flush().await.is_err() {
            return;
        }
        if reply.chunk.is_some() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
    let _ = socket.shutdown().await;
}

/// Creates a temporary directory and returns it together with its canonicalized path.
pub fn temp_workspace() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = dunce::canonicalize(tmp.path()).expect("canonicalize");
    (tmp, root)
}
