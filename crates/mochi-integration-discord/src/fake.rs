//! A Discord on this computer, for tests: the REST routes the plugin uses and the gateway, on one
//! loopback port. It keeps every request and message, and can be told to misbehave.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;

pub const TOKEN: &str = "fake.bot-token.value";
pub const APP: &str = "900";
const WAIT: Duration = Duration::from_secs(10);

/// One REST request, with its path as the plugin sent it after `/api/v10`.
#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("a JSON body")
    }

    /// `METHOD /path`.
    pub fn line(&self) -> String {
        format!("{} {}", self.method, self.path)
    }
}

/// What to answer instead of the usual.
#[derive(Clone)]
pub enum Reply {
    Status(u16, Value),
    /// Nothing until [`FakeDiscord::release`], then the usual.
    Held,
    /// The connection just ends.
    Dropped,
    /// Sent elsewhere.
    Redirect(String),
}

#[derive(Default)]
pub struct State {
    /// The bot token it accepts.
    pub token: String,
    /// Channel id to its name.
    pub channels: BTreeMap<String, String>,
    /// Channels in no server.
    pub private: Vec<String>,
    pub guilds: usize,
    /// Every REST request, oldest first.
    pub requests: Vec<Request>,
    /// Every gateway message, with the number of its connection, from 0.
    pub received: Vec<(usize, Value)>,
    /// The path and query of every gateway connection.
    pub connections: Vec<String>,
    /// How many of them have ended.
    pub ended: usize,
    /// Whether heartbeats are acknowledged.
    pub deaf: bool,
    pub heartbeat_ms: u64,
    /// What `resume_gateway_url` says; its own address when empty.
    pub resume_url: String,
    /// The close code for each coming connection as soon as it identifies or resumes.
    pub close_next: VecDeque<u16>,
    replies: Vec<(String, Reply)>,
    released: usize,
    seq: u64,
    sockets: Vec<mpsc::UnboundedSender<ToSocket>>,
}

enum ToSocket {
    Say(String),
    Close(u16),
    Drop,
}

struct Inner {
    state: Mutex<State>,
    changed: watch::Sender<()>,
    address: String,
}

pub struct FakeDiscord {
    inner: Arc<Inner>,
    task: JoinHandle<()>,
}

impl Drop for FakeDiscord {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeDiscord {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let inner = Arc::new(Inner {
            state: Mutex::new(State {
                token: TOKEN.into(),
                channels: BTreeMap::from([("500".into(), "alerts".into())]),
                guilds: 1,
                heartbeat_ms: 40_000,
                ..State::default()
            }),
            changed: watch::channel(()).0,
            address,
        });
        let task = tokio::spawn({
            let inner = inner.clone();
            async move {
                // Ends with this task, so nothing outlives the fake.
                let mut open = JoinSet::new();
                while let Ok((stream, _)) = listener.accept().await {
                    while open.try_join_next().is_some() {}
                    open.spawn(serve(inner.clone(), stream));
                }
            }
        });
        FakeDiscord { inner, task }
    }

    pub fn rest(&self) -> String {
        format!("http://{}/api/v10", self.inner.address)
    }

    pub fn gateway(&self) -> String {
        format!("ws://{}/gateway", self.inner.address)
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap()
    }

    /// Answers the next request that starts with `route` (`METHOD /path`) with `reply`.
    pub fn answer(&self, route: &str, reply: Reply) {
        self.state().replies.push((route.into(), reply));
    }

    /// Lets one held reply go.
    pub fn release(&self) {
        self.state().released += 1;
        self.inner.changed.send_replace(());
    }

    /// Waits until `look` finds what it wants in what has happened.
    pub async fn until<T>(&self, what: &str, mut look: impl FnMut(&State) -> Option<T>) -> T {
        let mut changed = self.inner.changed.subscribe();
        let found = async {
            loop {
                if let Some(found) = look(&self.state()) {
                    return found;
                }
                changed.changed().await.unwrap();
            }
        };
        match tokio::time::timeout(WAIT, found).await {
            Ok(found) => found,
            Err(_) => panic!("never: {what}"),
        }
    }

    /// The requests so far that start with `route`.
    pub fn requests(&self, route: &str) -> Vec<Request> {
        let state = self.state();
        let matching = state
            .requests
            .iter()
            .filter(|r| r.line().starts_with(route));
        matching.cloned().collect()
    }

    /// Waits for the `count`th request that starts with `route`.
    pub async fn request(&self, route: &str, count: usize) -> Request {
        self.until(&format!("{route} ({count})"), |state| {
            let mut matching = state
                .requests
                .iter()
                .filter(|r| r.line().starts_with(route));
            matching.nth(count - 1).cloned()
        })
        .await
    }

    /// Waits for the `count`th gateway message with this op.
    pub async fn op(&self, op: u64, count: usize) -> (usize, Value) {
        self.until(&format!("op {op} ({count})"), |state| {
            let mut matching = state.received.iter().filter(|(_, m)| m["op"] == op);
            matching.nth(count - 1).cloned()
        })
        .await
    }

    fn to_socket(&self, message: ToSocket) {
        let _ = self
            .state()
            .sockets
            .last()
            .expect("a connection")
            .send(message);
    }

    /// Sends a raw text over the latest connection.
    pub fn say(&self, text: impl ToString) {
        self.to_socket(ToSocket::Say(text.to_string()));
    }

    /// An event, with the next sequence number.
    pub fn dispatch(&self, event: &str, data: Value) {
        let line = self.inner.event(event, data);
        self.say(line);
    }

    pub fn close(&self, code: u16) {
        self.to_socket(ToSocket::Close(code));
    }

    /// Ends the latest connection without a word.
    pub fn drop_socket(&self) {
        self.to_socket(ToSocket::Drop);
    }
}

impl Inner {
    fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().unwrap());
        self.changed.send_replace(());
    }

    fn event(&self, event: &str, data: Value) -> Value {
        let mut state = self.state.lock().unwrap();
        state.seq += 1;
        json!({ "op": 0, "t": event, "s": state.seq, "d": data })
    }
}

async fn serve(inner: Arc<Inner>, stream: TcpStream) {
    let mut start = [0; 12];
    while let Ok(read) = stream.peek(&mut start).await {
        if read == 0 {
            return;
        }
        if read == start.len() {
            break;
        }
        tokio::task::yield_now().await;
    }
    if start.starts_with(b"GET /gateway") || start.starts_with(b"GET /resume") {
        gateway(inner, stream).await;
    } else {
        // An error is the plugin hanging up, which is its right.
        let _ = http(inner, stream).await;
    }
}

async fn read_request(stream: &mut TcpStream) -> std::io::Result<Request> {
    let mut bytes = Vec::new();
    let end = loop {
        if let Some(at) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        if stream.read_buf(&mut bytes).await? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
    };
    let head = String::from_utf8_lossy(&bytes[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
    let headers: BTreeMap<String, String> = lines
        .filter_map(|line| line.split_once(": "))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.to_string()))
        .collect();
    let length = headers.get("content-length").and_then(|n| n.parse().ok());
    let mut body = bytes.split_off(end + 4);
    while body.len() < length.unwrap_or(0) {
        if stream.read_buf(&mut body).await? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(Request {
        method: method.into(),
        path: path.strip_prefix("/api/v10").unwrap_or(path).into(),
        headers,
        body,
    })
}

async fn http(inner: Arc<Inner>, mut stream: TcpStream) -> std::io::Result<()> {
    let request = read_request(&mut stream).await?;
    let line = request.line();
    let mut reply = None;
    inner.change(|state| {
        let at = state
            .replies
            .iter()
            .position(|(route, _)| line.starts_with(route));
        reply = at.map(|at| state.replies.remove(at).1);
        state.requests.push(request.clone());
    });
    let (status, body, more) = match reply {
        Some(Reply::Dropped) => return Ok(()),
        Some(Reply::Status(status, body)) => (status, body, String::new()),
        Some(Reply::Redirect(to)) => (302, Value::Null, format!("location: {to}\r\n")),
        Some(Reply::Held) => {
            let mut changed = inner.changed.subscribe();
            loop {
                {
                    let mut state = inner.state.lock().unwrap();
                    if state.released > 0 {
                        state.released -= 1;
                        break;
                    }
                }
                if changed.changed().await.is_err() {
                    return Ok(());
                }
            }
            usual(&inner, &request)
        }
        None => usual(&inner, &request),
    };
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let head = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n{more}content-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all((head + &body).as_bytes()).await?;
    stream.shutdown().await
}

fn usual(inner: &Inner, request: &Request) -> (u16, Value, String) {
    let state = inner.state.lock().unwrap();
    let (status, body) = route(&state, request);
    (status, body, String::new())
}

fn route(state: &State, request: &Request) -> (u16, Value) {
    let parts: Vec<&str> = request.path.trim_start_matches('/').split('/').collect();
    let method = request.method.as_str();
    match (method, parts.as_slice()) {
        ("POST", ["interactions", _, _, "callback"]) => return (204, Value::Null),
        ("DELETE", ["webhooks", ..]) => return (204, Value::Null),
        (_, ["webhooks", ..]) => return (200, json!({ "id": "1" })),
        _ => {}
    }
    let expected = format!("Bot {}", state.token);
    if request.headers.get("authorization") != Some(&expected) {
        return (401, json!({ "message": "401: Unauthorized", "code": 0 }));
    }
    match (method, parts.as_slice()) {
        ("GET", ["applications", "@me"]) => (200, json!({ "id": APP })),
        ("GET", ["users", "@me", "guilds"]) => (
            200,
            (0..state.guilds)
                .map(|n| json!({ "id": n.to_string() }))
                .collect(),
        ),
        ("PUT", ["applications", _, "commands"]) => (200, json!([])),
        ("GET", ["channels", id]) => match state.channels.get(*id) {
            Some(name) if state.private.iter().any(|p| p == id) => {
                (200, json!({ "id": id, "name": name }))
            }
            Some(name) => (200, json!({ "id": id, "name": name, "guild_id": "0" })),
            None => (404, json!({ "message": "Unknown Channel", "code": 10003 })),
        },
        ("POST", ["users", "@me", "channels"]) => {
            let user = request.json()["recipient_id"].as_str().unwrap().to_string();
            let person =
                json!({ "id": user, "username": format!("user{user}"), "global_name": null });
            (
                200,
                json!({ "id": format!("77{user}"), "recipients": [person] }),
            )
        }
        ("POST", ["channels", _, "messages"]) => (200, json!({ "id": "1" })),
        _ => (404, json!({ "message": "404: Not Found", "code": 0 })),
    }
}

async fn gateway(inner: Arc<Inner>, stream: TcpStream) {
    let mut path = String::new();
    #[allow(clippy::result_large_err)] // The library's own type.
    let callback = |request: &tokio_tungstenite::tungstenite::handshake::server::Request,
                    response| {
        path = request.uri().to_string();
        Ok(response)
    };
    let Ok(mut socket) = tokio_tungstenite::accept_hdr_async(stream, callback).await else {
        return;
    };
    let (sender, mut orders) = mpsc::unbounded_channel();
    let mut number = 0;
    let mut interval = 0;
    inner.change(|state| {
        number = state.connections.len();
        interval = state.heartbeat_ms;
        state.connections.push(path);
        state.sockets.push(sender);
    });
    let hello = json!({ "op": 10, "d": { "heartbeat_interval": interval } });
    let _ = socket.send(Message::text(hello.to_string())).await;
    loop {
        let close = tokio::select! {
            order = orders.recv() => match order {
                Some(ToSocket::Say(text)) => {
                    let _ = socket.send(Message::text(text)).await;
                    None
                }
                Some(ToSocket::Close(code)) => Some(code),
                Some(ToSocket::Drop) | None => break,
            },
            message = socket.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    let message: Value = serde_json::from_str(&text).unwrap();
                    let (answer, close) = heard(&inner, &message);
                    inner.change(|state| state.received.push((number, message)));
                    if let Some(answer) = answer {
                        let _ = socket.send(Message::text(answer.to_string())).await;
                    }
                    close
                }
                Some(Ok(_)) => None,
                Some(Err(_)) | None => break,
            },
        };
        if let Some(code) = close {
            let frame = CloseFrame {
                code: code.into(),
                reason: "".into(),
            };
            let _ = socket.close(Some(frame)).await;
            while let Some(Ok(_)) = socket.next().await {}
            break;
        }
    }
    inner.change(|state| state.ended += 1);
}

/// What to say to a message from the plugin, or the code to close with.
fn heard(inner: &Inner, message: &Value) -> (Option<Value>, Option<u16>) {
    let op = message["op"].as_u64();
    if op == Some(1) {
        let deaf = inner.state.lock().unwrap().deaf;
        return ((!deaf).then(|| json!({ "op": 11 })), None);
    }
    let (resume, right) = {
        let mut state = inner.state.lock().unwrap();
        if let Some(code) = state.close_next.pop_front() {
            return (None, Some(code));
        }
        let resume = if state.resume_url.is_empty() {
            format!("ws://{}/resume", inner.address)
        } else {
            state.resume_url.clone()
        };
        (resume, message["d"]["token"] == state.token.as_str())
    };
    match op {
        Some(2 | 6) if !right => (None, Some(4004)),
        Some(2) => {
            let ready = json!({ "session_id": "session-1", "resume_gateway_url": resume });
            (Some(inner.event("READY", ready)), None)
        }
        Some(6) => (Some(inner.event("RESUMED", json!({}))), None),
        _ => (None, None),
    }
}
