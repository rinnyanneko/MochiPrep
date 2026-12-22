//! A Telegram on this computer, for tests: the Bot API methods the plugin uses, under any
//! `/bot<token>/`. It keeps every request, holds updates until they are read, and can be told to
//! misbehave.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};

pub const TOKEN: &str = "123456:AAfakefakefakefakefakefakefakefake01";
pub const BOT_ID: i64 = 1000;
pub const USERNAME: &str = "MochiBot";
/// A channel the bot may post in, also known by its name.
pub const CHANNEL: &str = "-100700";
pub const CHANNEL_NAME: &str = "@mochinews";
const WAIT: Duration = Duration::from_secs(10);

/// One request.
#[derive(Clone, Debug)]
pub struct Request {
    /// `POST` or `GET`.
    pub http: String,
    /// As sent: `/bot<token>/<method>`.
    pub path: String,
    /// The Bot API method.
    pub method: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

/// One part of a multipart body.
#[derive(Clone, Debug)]
pub struct Part {
    pub name: String,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("a JSON body")
    }

    /// The parts of a multipart body.
    pub fn parts(&self) -> Vec<Part> {
        let kind = self
            .headers
            .get("content-type")
            .cloned()
            .unwrap_or_default();
        let boundary = kind.split("boundary=").nth(1).expect("a multipart body");
        let marker = format!("--{boundary}");
        let mut parts = Vec::new();
        for raw in split(&self.body, marker.as_bytes()).into_iter().skip(1) {
            let raw = raw.strip_prefix(b"\r\n").unwrap_or(raw);
            let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
                continue;
            };
            let head = String::from_utf8_lossy(&raw[..end]).into_owned();
            let body = &raw[end + 4..];
            let body = body.strip_suffix(b"\r\n").unwrap_or(body);
            let mut name = String::new();
            let mut content_type = None;
            for line in head.split("\r\n") {
                let lower = line.to_ascii_lowercase();
                if lower.starts_with("content-disposition") {
                    if let Some(at) = line.find("name=\"") {
                        let rest = &line[at + 6..];
                        name = rest[..rest.find('"').unwrap_or(rest.len())].to_string();
                    }
                } else if let Some(kind) = lower.strip_prefix("content-type: ") {
                    content_type = Some(kind.to_string());
                }
            }
            parts.push(Part {
                name,
                content_type,
                body: body.to_vec(),
            });
        }
        parts
    }
}

fn split<'a>(bytes: &'a [u8], marker: &[u8]) -> Vec<&'a [u8]> {
    let mut pieces = Vec::new();
    let mut rest = bytes;
    while let Some(at) = rest.windows(marker.len()).position(|w| w == marker) {
        pieces.push(&rest[..at]);
        rest = &rest[at + marker.len()..];
    }
    pieces.push(rest);
    pieces
}

/// What to answer instead of the usual.
#[derive(Clone)]
pub enum Reply {
    Status(u16, Value),
    /// Nothing until [`FakeTelegram::release`], then the usual.
    Held,
    /// The connection just ends.
    Dropped,
    /// Sent elsewhere.
    Redirect(String),
}

pub struct State {
    /// The bot token it accepts.
    pub token: String,
    /// `getChat` answers, by chat id.
    pub chats: BTreeMap<String, Value>,
    /// `getChatMember` answers for the bot, by chat id.
    pub bot_in: BTreeMap<String, Value>,
    /// Chats `getChat` fails for every time, as when Telegram cannot be asked about them.
    pub unreachable: BTreeSet<String>,
    /// Chats whose command menus Telegram refuses, as it does a person's who never wrote to
    /// the bot.
    pub menus_refused: BTreeSet<String>,
    /// Every `getUpdates` is answered 409, as when another program reads the bot.
    pub conflict: bool,
    /// Every request, oldest first.
    pub requests: Vec<Request>,
    /// Updates not yet confirmed by a later offset.
    pub updates: Vec<Value>,
    /// `getUpdates` calls open now, and the most ever open at once.
    pub polling: usize,
    pub most_polling: usize,
    next_update: i64,
    next_message: i64,
    replies: Vec<(String, Reply)>,
    released: usize,
}

struct Inner {
    state: Mutex<State>,
    changed: watch::Sender<()>,
    address: String,
}

pub struct FakeTelegram {
    inner: Arc<Inner>,
    task: JoinHandle<()>,
}

impl Drop for FakeTelegram {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeTelegram {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let chats = BTreeMap::from([
            (
                "42".to_string(),
                json!({ "id": 42, "type": "private", "first_name": "Ann" }),
            ),
            (
                "-100500".to_string(),
                json!({ "id": -100500, "type": "supergroup", "title": "Traders" }),
            ),
            (
                CHANNEL.to_string(),
                json!({ "id": -100700, "type": "channel", "title": "News" }),
            ),
            (
                CHANNEL_NAME.to_string(),
                json!({ "id": -100700, "type": "channel", "title": "News", "username": "mochinews" }),
            ),
        ]);
        let admin = json!({ "status": "administrator", "can_post_messages": true });
        let bot_in = BTreeMap::from([
            (CHANNEL.to_string(), admin.clone()),
            (CHANNEL_NAME.to_string(), admin),
        ]);
        let inner = Arc::new(Inner {
            state: Mutex::new(State {
                token: TOKEN.into(),
                chats,
                bot_in,
                unreachable: BTreeSet::new(),
                menus_refused: BTreeSet::new(),
                conflict: false,
                requests: Vec::new(),
                updates: Vec::new(),
                polling: 0,
                most_polling: 0,
                next_update: 1,
                next_message: 1,
                replies: Vec::new(),
                released: 0,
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
                    open.spawn(http(inner.clone(), stream));
                }
            }
        });
        FakeTelegram { inner, task }
    }

    /// `http://127.0.0.1:<port>`, in place of `https://api.telegram.org`.
    pub fn address(&self) -> String {
        format!("http://{}", self.inner.address)
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap()
    }

    /// Changes the state, waking whoever waits for a change.
    pub fn change(&self, change: impl FnOnce(&mut State)) {
        self.inner.change(change);
    }

    /// Answers the next call of `method` with `reply`.
    pub fn answer(&self, method: &str, reply: Reply) {
        self.state().replies.push((method.into(), reply));
    }

    /// Lets one held reply go.
    pub fn release(&self) {
        self.change(|state| state.released += 1);
    }

    /// An update of `kind` (`message`, `callback_query`) for the next `getUpdates`; its id.
    pub fn update(&self, kind: &str, body: Value) -> i64 {
        let mut id = 0;
        self.change(|state| {
            id = state.next_update;
            state.next_update += 1;
            state.updates.push(json!({ "update_id": id, kind: body }));
        });
        id
    }

    /// An update as given, as when Telegram sends one again that was not confirmed.
    pub fn push(&self, update: Value) {
        self.change(|state| {
            // Later updates come after it, as Telegram numbers them.
            let id = update["update_id"].as_i64().unwrap_or(0);
            state.next_update = state.next_update.max(id + 1);
            state.updates.push(update);
        });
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

    /// The requests so far for methods that start with `method`.
    pub fn requests(&self, method: &str) -> Vec<Request> {
        let state = self.state();
        let matching = state
            .requests
            .iter()
            .filter(|r| r.method.starts_with(method));
        matching.cloned().collect()
    }

    /// Waits for the `count`th request of `method`.
    pub async fn request(&self, method: &str, count: usize) -> Request {
        self.until(&format!("{method} ({count})"), |state| {
            let mut matching = state.requests.iter().filter(|r| r.method == method);
            matching.nth(count - 1).cloned()
        })
        .await
    }
}

impl Inner {
    fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().unwrap());
        self.changed.send_replace(());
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
    let (http, path) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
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
    let method = path.rsplit('/').next().unwrap_or_default().to_string();
    Ok(Request {
        http: http.into(),
        path: path.into(),
        method,
        headers,
        body,
    })
}

async fn http(inner: Arc<Inner>, mut stream: TcpStream) {
    // An error is the plugin hanging up, which is its right.
    let _ = answer(inner, &mut stream).await;
}

async fn answer(inner: Arc<Inner>, stream: &mut TcpStream) -> std::io::Result<()> {
    let request = read_request(stream).await?;
    let mut reply = None;
    inner.change(|state| {
        let at = state
            .replies
            .iter()
            .position(|(method, _)| *method == request.method);
        reply = at.map(|at| state.replies.remove(at).1);
        state.requests.push(request.clone());
    });
    let (status, body, more) = match reply {
        Some(Reply::Dropped) => return Ok(()),
        Some(Reply::Status(status, body)) => (status, body, String::new()),
        Some(Reply::Redirect(to)) => (302, Value::Null, format!("location: {to}\r\n")),
        Some(Reply::Held) => {
            if !released(&inner).await {
                return Ok(());
            }
            usual(&inner, &request).await
        }
        None => usual(&inner, &request).await,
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

/// Waits for a release; `false` when the fake is gone first.
async fn released(inner: &Inner) -> bool {
    let mut changed = inner.changed.subscribe();
    loop {
        {
            let mut state = inner.state.lock().unwrap();
            if state.released > 0 {
                state.released -= 1;
                return true;
            }
        }
        if changed.changed().await.is_err() {
            return false;
        }
    }
}

fn ok(result: Value) -> (u16, Value, String) {
    (200, json!({ "ok": true, "result": result }), String::new())
}

/// A chat id as the plugin sent it, a number or a name, as the fake's maps key it.
fn id_text(id: &Value) -> String {
    match id {
        Value::String(id) => id.clone(),
        other => other.to_string(),
    }
}

fn failed(status: u16, description: &str) -> (u16, Value, String) {
    let body = json!({ "ok": false, "error_code": status, "description": description });
    (status, body, String::new())
}

async fn usual(inner: &Inner, request: &Request) -> (u16, Value, String) {
    let Some(token) = request
        .path
        .strip_prefix("/bot")
        .and_then(|rest| rest.split('/').next())
    else {
        return failed(404, "Not Found");
    };
    if token != inner.state.lock().unwrap().token {
        return failed(401, "Unauthorized");
    }
    let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
    match request.method.as_str() {
        "getMe" => {
            ok(json!({ "id": BOT_ID, "is_bot": true, "first_name": "Mochi", "username": USERNAME }))
        }
        "getUpdates" => {
            inner.change(|state| {
                state.polling += 1;
                state.most_polling = state.most_polling.max(state.polling);
            });
            // Counted out also when the plugin hangs up while it waits.
            let _open = Polling(inner);
            updates(inner, &body).await
        }
        "getChat" => {
            let id = id_text(&body["chat_id"]);
            let state = inner.state.lock().unwrap();
            if state.unreachable.contains(&id) {
                return failed(500, "Internal Server Error");
            }
            match state.chats.get(&id) {
                Some(chat) => ok(chat.clone()),
                None => failed(400, "Bad Request: chat not found"),
            }
        }
        "getChatMember" => {
            let id = match &body["chat_id"] {
                Value::String(id) => id.clone(),
                other => other.to_string(),
            };
            let state = inner.state.lock().unwrap();
            match state.bot_in.get(&id) {
                Some(member) if body["user_id"] == BOT_ID => ok(member.clone()),
                _ => failed(400, "Bad Request: member not found"),
            }
        }
        "setMyCommands" | "deleteMyCommands" => {
            let chat = id_text(&body["scope"]["chat_id"]);
            if inner.state.lock().unwrap().menus_refused.contains(&chat) {
                return failed(400, "Bad Request: chat not found");
            }
            ok(json!(true))
        }
        "sendChatAction" | "answerCallbackQuery" => ok(json!(true)),
        "sendMessage" | "sendPhoto" => {
            let mut state = inner.state.lock().unwrap();
            state.next_message += 1;
            ok(json!({ "message_id": state.next_message }))
        }
        _ => failed(404, "Not Found"),
    }
}

struct Polling<'a>(&'a Inner);

impl Drop for Polling<'_> {
    fn drop(&mut self) {
        self.0.change(|state| state.polling -= 1);
    }
}

/// The updates after the offset, once there are any: Telegram holds the call open until then.
async fn updates(inner: &Inner, body: &Value) -> (u16, Value, String) {
    let offset = body["offset"].as_i64().unwrap_or(0);
    let after = |update: &Value| update["update_id"].as_i64().unwrap_or(0) >= offset;
    // Asking from an offset confirms what came before it; a call still waiting confirms nothing.
    inner.change(|state| state.updates.retain(after));
    let mut changed = inner.changed.subscribe();
    loop {
        {
            let state = inner.state.lock().unwrap();
            if state.conflict {
                return failed(409, "Conflict: terminated by other getUpdates request");
            }
            let new: Vec<Value> = state.updates.iter().filter(|u| after(u)).cloned().collect();
            if !new.is_empty() {
                return ok(Value::Array(new));
            }
        }
        if changed.changed().await.is_err() {
            return ok(json!([]));
        }
    }
}
