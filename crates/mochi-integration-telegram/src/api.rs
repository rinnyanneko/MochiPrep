//! Telegram's Bot API, as far as this plugin needs it.
//!
//! The token is in every address, so no address, `reqwest` error or Telegram answer text ever
//! leaves this file: a failure is one of a few fixed kinds. A message is never sent again after
//! an unknown outcome.

use std::time::Duration;

use mochi_plugin_protocol::integration::IntegrationError;
use mochi_plugin_sdk::integration::tls_config;
use reqwest::multipart::{Form, Part};
use reqwest::Url;
use serde_json::{json, Value};
use tokio::time::Instant;
use zeroize::Zeroizing;

/// Beyond this, a rate limit counts as a refusal.
const RATE_WAIT_MAX: Duration = Duration::from_secs(10);
/// How long Telegram holds `getUpdates` open when there is nothing new.
pub const POLL_SECONDS: u64 = 50;
/// The name a chart is sent under.
const IMAGE_NAME: &str = "chart.png";

/// Where the API is: Telegram, or a fake on this computer in a test build.
#[derive(Clone, Debug)]
pub struct Base(Url);

impl Base {
    pub fn telegram() -> Self {
        Base(Url::parse("https://api.telegram.org").expect("a constant address"))
    }

    /// `None` for anything but plain HTTP to this computer, with no name or password in it.
    #[cfg(feature = "fake")]
    pub fn fake(url: &str) -> Option<Self> {
        let url = Url::parse(url).ok()?;
        let plain = url.scheme() == "http"
            && url.host_str() == Some("127.0.0.1")
            && url.username().is_empty()
            && url.password().is_none();
        plain.then_some(Base(url))
    }

    pub fn host(&self) -> &str {
        self.0.host_str().unwrap_or_default()
    }
}

/// How long a call may take, its answer included.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub call: Duration,
    /// `getUpdates`, which Telegram holds open for [`POLL_SECONDS`].
    pub poll: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            call: Duration::from_secs(10),
            poll: Duration::from_secs(60),
        }
    }
}

/// Why a call failed, without anything Telegram wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// Telegram does not accept the bot token.
    Unauthorized,
    /// Another program reads this bot's updates.
    Conflict,
    /// Telegram said no. `code` is its `error_code`, when it gave one.
    Refused { status: u16, code: Option<i64> },
    /// The group became a supergroup, with this id.
    Migrated(String),
    /// It may or may not have been done.
    Unknown,
}

impl Failure {
    pub fn text(&self) -> String {
        match self {
            Failure::Unauthorized => "Telegram does not accept this bot token".into(),
            Failure::Conflict => {
                "Another program reads this bot's messages: a second copy, or a webhook set elsewhere"
                    .into()
            }
            Failure::Refused { status: 403, .. } => {
                "This person has not started a chat with the bot, or blocked it".into()
            }
            Failure::Refused { status: 429, .. } => "Telegram asked the bot to slow down".into(),
            Failure::Refused { status, .. } => format!("Telegram refused it (status {status})"),
            Failure::Migrated(id) => format!("This group has a new id: {id}"),
            Failure::Unknown => {
                "Telegram did not answer, so it may or may not have arrived".into()
            }
        }
    }
}

impl From<Failure> for IntegrationError {
    fn from(failure: Failure) -> Self {
        let text = failure.text();
        match failure {
            Failure::Unknown => IntegrationError::Unknown { text },
            _ => IntegrationError::Refused { text },
        }
    }
}

pub struct Me {
    pub id: String,
    pub username: String,
}

pub struct Chat {
    pub name: String,
    pub private: bool,
    /// A channel: only its admins post, and nobody there sends the bot commands.
    pub channel: bool,
}

/// A chat's id as Telegram takes it: a number when it is one.
pub fn chat_id(id: &str) -> Value {
    id.parse::<i64>()
        .map_or_else(|_| json!(id), |number| json!(number))
}

/// What a call sends.
enum Sent<'a> {
    Json(&'a Value),
    Photo { body: &'a Value, png: Vec<u8> },
}

pub struct Api {
    client: reqwest::Client,
    base: Base,
    token: Zeroizing<String>,
    limits: Limits,
}

impl std::fmt::Debug for Api {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Api")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

/// Whether `token` has the shape of a bot token, so it cannot change an address.
fn is_token(token: &str) -> bool {
    let Some((bot, secret)) = token.split_once(':') else {
        return false;
    };
    (1..=20).contains(&bot.len())
        && bot.bytes().all(|b| b.is_ascii_digit())
        && (30..=64).contains(&secret.len())
        && secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

impl Api {
    /// A token of the wrong shape is never sent anywhere.
    pub fn new(base: Base, token: Zeroizing<String>) -> Result<Self, Failure> {
        if !is_token(&token) {
            return Err(Failure::Unauthorized);
        }
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(tls_config())
            .no_proxy()
            // A redirect must not carry the token to another host.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("an HTTP client with a preconfigured TLS config always builds");
        Ok(Api {
            client,
            base,
            token,
            limits: Limits::default(),
        })
    }

    pub fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    pub async fn me(&self) -> Result<Me, Failure> {
        let me = self.call("getMe", &json!({})).await?;
        Ok(Me {
            id: number_or_text(&me["id"])?,
            username: me["username"].as_str().ok_or(Failure::Unknown)?.to_string(),
        })
    }

    /// What came after `offset`, waiting up to [`POLL_SECONDS`] for something.
    pub async fn updates(&self, offset: i64) -> Result<Vec<Value>, Failure> {
        let body = json!({
            "offset": offset,
            "timeout": POLL_SECONDS,
            "allowed_updates": ["message", "callback_query", "my_chat_member"],
        });
        let updates = self
            .request("getUpdates", Sent::Json(&body), self.limits.poll)
            .await?;
        updates.as_array().cloned().ok_or(Failure::Unknown)
    }

    pub async fn chat(&self, id: &str) -> Result<Chat, Failure> {
        let chat = self
            .call("getChat", &json!({ "chat_id": chat_id(id) }))
            .await?;
        let private = chat["type"] == "private";
        let channel = chat["type"] == "channel";
        let name = if private {
            let first = chat["first_name"].as_str().unwrap_or_default();
            match chat["last_name"].as_str() {
                Some(last) => format!("{first} {last}"),
                None => first.to_string(),
            }
        } else {
            chat["title"].as_str().unwrap_or_default().to_string()
        };
        let name = if name.trim().is_empty() {
            id.to_string()
        } else {
            name
        };
        Ok(Chat {
            name,
            private,
            channel,
        })
    }

    /// Whether the bot `me` may post in the channel `id`: its creator, or an admin allowed to.
    pub async fn may_post(&self, id: &str, me: &str) -> Result<bool, Failure> {
        let member = self
            .call(
                "getChatMember",
                &json!({ "chat_id": chat_id(id), "user_id": chat_id(me) }),
            )
            .await?;
        Ok(match member["status"].as_str() {
            Some("creator") => true,
            Some("administrator") => member["can_post_messages"] == true,
            _ => false,
        })
    }

    pub async fn set_commands(
        &self,
        scope: &Value,
        language: Option<&str>,
        all: &Value,
    ) -> Result<(), Failure> {
        let mut body = json!({ "commands": all, "scope": scope });
        if let Some(language) = language {
            body["language_code"] = language.into();
        }
        self.call("setMyCommands", &body).await.map(drop)
    }

    pub async fn delete_commands(
        &self,
        scope: &Value,
        language: Option<&str>,
    ) -> Result<(), Failure> {
        let mut body = json!({ "scope": scope });
        if let Some(language) = language {
            body["language_code"] = language.into();
        }
        self.call("deleteMyCommands", &body).await.map(drop)
    }

    pub async fn send(&self, body: &Value) -> Result<(), Failure> {
        self.call("sendMessage", body).await.map(drop)
    }

    /// `body`'s fields go as form fields beside the picture.
    pub async fn send_photo(&self, body: &Value, png: Vec<u8>) -> Result<(), Failure> {
        let sent = Sent::Photo { body, png };
        self.request("sendPhoto", sent, self.limits.call)
            .await
            .map(drop)
    }

    /// "typing…" in `chat`, for a few seconds.
    pub async fn typing(&self, chat: &str) -> Result<(), Failure> {
        let body = json!({ "chat_id": chat_id(chat), "action": "typing" });
        self.call("sendChatAction", &body).await.map(drop)
    }

    /// Stops the pressed button's spinner, saying nothing.
    pub async fn answer_press(&self, id: &str) -> Result<(), Failure> {
        let body = json!({ "callback_query_id": id });
        self.call("answerCallbackQuery", &body).await.map(drop)
    }

    async fn call(&self, method: &str, body: &Value) -> Result<Value, Failure> {
        self.request(method, Sent::Json(body), self.limits.call)
            .await
    }

    /// One request, and a second one only when Telegram said to wait a moment: that is the only
    /// answer which says that nothing was done and that trying again is right. `limit` is for all
    /// of it.
    async fn request(
        &self,
        method: &str,
        sent: Sent<'_>,
        limit: Duration,
    ) -> Result<Value, Failure> {
        let deadline = Instant::now() + limit;
        for last in [false, true] {
            match tokio::time::timeout_at(deadline, self.once(method, &sent)).await {
                Ok(Once::Done(result)) => return result,
                Ok(Once::Wait(wait))
                    if !last && wait <= RATE_WAIT_MAX && Instant::now() + wait < deadline =>
                {
                    tokio::time::sleep(wait).await;
                }
                Ok(Once::Wait(_)) => break,
                Err(_) => return Err(Failure::Unknown),
            }
        }
        Err(SLOW_DOWN)
    }

    async fn once(&self, method: &str, sent: &Sent<'_>) -> Once {
        let mut url = self.base.0.clone();
        let bot = Zeroizing::new(format!("bot{}", self.token.as_str()));
        url.path_segments_mut()
            .expect("an http address has a path")
            .extend([bot.as_str(), method]);
        let request = self.client.post(url);
        let request = match sent {
            Sent::Json(body) => request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string()),
            Sent::Photo { body, png } => {
                let mut form = Form::new();
                for (name, value) in body.as_object().into_iter().flatten() {
                    let text = match value {
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    };
                    form = form.text(name.clone(), text);
                }
                let photo = Part::bytes(png.clone())
                    .file_name(IMAGE_NAME)
                    .mime_str("image/png")
                    .expect("a constant type");
                request.multipart(form.part("photo", photo))
            }
        };
        let Ok(response) = request.send().await else {
            return Once::Done(Err(Failure::Unknown));
        };
        let status = response.status().as_u16();
        let Ok(body) = response.bytes().await else {
            return Once::Done(Err(Failure::Unknown));
        };
        if response_is_server_error(status) {
            return Once::Done(Err(Failure::Unknown));
        }
        let said: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if status == 200 && said["ok"] == true {
            return Once::Done(Ok(said["result"].clone()));
        }
        let code = said["error_code"].as_i64();
        let failure = match status {
            // Done, whatever came back: it cannot be told apart from a lost answer.
            200 => Failure::Unknown,
            401 => Failure::Unauthorized,
            409 => Failure::Conflict,
            429 => {
                let wait = said["parameters"]["retry_after"]
                    .as_u64()
                    .map(Duration::from_secs);
                return Once::Wait(wait.unwrap_or(Duration::MAX));
            }
            _ => match number_or_text(&said["parameters"]["migrate_to_chat_id"]) {
                Ok(id) => Failure::Migrated(id),
                Err(_) => Failure::Refused { status, code },
            },
        };
        Once::Done(Err(failure))
    }
}

fn response_is_server_error(status: u16) -> bool {
    (500..600).contains(&status)
}

const SLOW_DOWN: Failure = Failure::Refused {
    status: 429,
    code: Some(429),
};

/// What became of one request.
enum Once {
    Done(Result<Value, Failure>),
    /// Not done: Telegram asks to wait this long first.
    Wait(Duration),
}

fn number_or_text(value: &Value) -> Result<String, Failure> {
    match value {
        Value::Number(number) => Ok(number.to_string()),
        Value::String(text) => Ok(text.clone()),
        _ => Err(Failure::Unknown),
    }
}
