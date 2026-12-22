//! Discord's REST API, as far as this plugin needs it.
//!
//! A message is never sent again after an unknown outcome. Nothing here puts Discord's answer, an
//! address or a token in an error: addresses hold interaction tokens, and answers quote messages.

use std::time::Duration;

use mochi_plugin_protocol::integration::IntegrationError;
use mochi_plugin_sdk::integration::tls_config;
use reqwest::header::{HeaderValue, AUTHORIZATION};
use reqwest::multipart::{Form, Part};
use reqwest::{Method, Url};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::message::IMAGE_NAME;

/// Discord asks for this form.
pub const USER_AGENT: &str = concat!(
    "DiscordBot (https://github.com/rinnyanneko/MochiPrep, ",
    env!("CARGO_PKG_VERSION"),
    ")"
);
/// Beyond this, a rate limit counts as a refusal.
const RATE_WAIT_MAX: Duration = Duration::from_secs(10);

/// Where the API is: Discord, or a fake on this computer in a test build.
#[derive(Clone)]
pub struct Base(Url);

impl Base {
    pub fn discord() -> Self {
        Base(Url::parse("https://discord.com/api/v10").expect("a constant address"))
    }

    /// `None` for anything but plain HTTP to this computer.
    #[cfg(feature = "fake")]
    pub fn fake(url: &str) -> Option<Self> {
        let url = Url::parse(url).ok()?;
        (url.scheme() == "http" && url.host_str() == Some("127.0.0.1")).then_some(Base(url))
    }
}

/// How long a call may take, its answer included.
#[derive(Clone, Copy)]
pub struct Limits {
    pub call: Duration,
    /// Discord gives an interaction 3 seconds.
    pub acknowledge: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            call: Duration::from_secs(10),
            acknowledge: Duration::from_millis(2500),
        }
    }
}

/// Why a call failed, without anything Discord wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// Discord does not accept the bot token.
    Unauthorized,
    /// Discord said no. `code` is its own error code, 0 when it gave none.
    Refused { status: u16, code: u64 },
    /// It may or may not have been done.
    Unknown,
}

impl Failure {
    pub fn text(self) -> String {
        match self {
            Failure::Unauthorized => "Discord does not accept this bot token".into(),
            Failure::Refused { code: 50007, .. } => {
                "This person does not accept messages from the bot".into()
            }
            Failure::Refused { status: 403, .. } => "The bot may not do that there".into(),
            Failure::Refused { status: 404, .. } => "Discord does not have that any more".into(),
            Failure::Refused { status: 429, .. } => "Discord asked the bot to slow down".into(),
            Failure::Refused { status, code } => {
                format!("Discord refused it (status {status}, code {code})")
            }
            Failure::Unknown => "Discord did not answer, so it may or may not have arrived".into(),
        }
    }
}

impl From<Failure> for IntegrationError {
    fn from(failure: Failure) -> Self {
        let text = failure.text();
        match failure {
            Failure::Unknown => IntegrationError::Unknown { text },
            Failure::Unauthorized | Failure::Refused { .. } => IntegrationError::Refused { text },
        }
    }
}

pub struct Channel {
    pub name: String,
    /// The server it is in; a private chat has none.
    pub guild: Option<String>,
}

/// A private chat with one person.
pub struct Dm {
    pub channel: String,
    pub name: String,
}

/// What a call sends.
enum Sent<'a> {
    Nothing,
    Json(&'a Value),
    Chart { message: &'a Value, png: Vec<u8> },
}

pub struct Rest {
    client: reqwest::Client,
    base: Base,
    limits: Limits,
    bot: HeaderValue,
}

impl Rest {
    pub fn new(base: Base, token: &Zeroizing<String>, limits: Limits) -> Result<Self, Failure> {
        let bot = Zeroizing::new(format!("Bot {}", token.as_str()));
        // A token no header can hold is none of Discord's.
        let mut bot = HeaderValue::from_str(&bot).map_err(|_| Failure::Unauthorized)?;
        bot.set_sensitive(true);
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(tls_config())
            .user_agent(USER_AGENT)
            .no_proxy()
            // A redirect must not carry the token to another host.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("an HTTP client with a preconfigured TLS config always builds");
        Ok(Rest {
            client,
            base,
            limits,
            bot,
        })
    }

    /// The bot's application, which also proves the token.
    pub async fn application_id(&self) -> Result<String, Failure> {
        let app = self
            .as_bot(Method::GET, &["applications", "@me"], Sent::Nothing)
            .await?;
        text(&app["id"])
    }

    /// Whether the bot was added to any server.
    pub async fn in_a_server(&self) -> Result<bool, Failure> {
        let guilds = self
            .as_bot(Method::GET, &["users", "@me", "guilds"], Sent::Nothing)
            .await?;
        guilds
            .as_array()
            .map(|all| !all.is_empty())
            .ok_or(Failure::Unknown)
    }

    /// Replaces all of the application's global commands.
    pub async fn set_commands(&self, app: &str, all: &Value) -> Result<(), Failure> {
        let path = ["applications", app, "commands"];
        self.as_bot(Method::PUT, &path, Sent::Json(all)).await?;
        Ok(())
    }

    pub async fn channel(&self, id: &str) -> Result<Channel, Failure> {
        let channel = self
            .as_bot(Method::GET, &["channels", id], Sent::Nothing)
            .await?;
        Ok(Channel {
            name: channel["name"].as_str().unwrap_or(id).to_string(),
            guild: channel["guild_id"].as_str().map(str::to_string),
        })
    }

    /// The private chat with `user`, opened if there is none yet. Sends them nothing.
    pub async fn open_dm(&self, user: &str) -> Result<Dm, Failure> {
        let body = serde_json::json!({ "recipient_id": user });
        let path = ["users", "@me", "channels"];
        let dm = self.as_bot(Method::POST, &path, Sent::Json(&body)).await?;
        let person = &dm["recipients"][0];
        let name = person["global_name"]
            .as_str()
            .or_else(|| person["username"].as_str());
        Ok(Dm {
            channel: text(&dm["id"])?,
            name: name.unwrap_or(user).to_string(),
        })
    }

    pub async fn send(&self, channel: &str, body: &Value) -> Result<(), Failure> {
        let path = ["channels", channel, "messages"];
        self.as_bot(Method::POST, &path, Sent::Json(body)).await?;
        Ok(())
    }

    // The calls below are authorised by the interaction's own token, so the bot's is not sent.

    /// Tells Discord the interaction was received. Not repeated: too late is too late.
    pub async fn acknowledge(&self, id: &str, token: &str, body: &Value) -> Result<(), Failure> {
        let path = ["interactions", id, token, "callback"];
        let sent = Sent::Json(body);
        let call = self.once(Method::POST, &path, false, &sent);
        match tokio::time::timeout(self.limits.acknowledge, call).await {
            Ok(Once::Done(result)) => result.map(|_| ()),
            Ok(Once::Wait(_)) => Err(SLOW_DOWN),
            Err(_) => Err(Failure::Unknown),
        }
    }

    /// Puts the answer in place of "thinking…".
    pub async fn edit_answer(
        &self,
        app: &str,
        token: &str,
        body: &Value,
        png: Option<Vec<u8>>,
    ) -> Result<(), Failure> {
        let path = ["webhooks", app, token, "messages", "@original"];
        let sent = match png {
            Some(png) => Sent::Chart { message: body, png },
            None => Sent::Json(body),
        };
        self.call(Method::PATCH, &path, false, sent).await?;
        Ok(())
    }

    pub async fn delete_answer(&self, app: &str, token: &str) -> Result<(), Failure> {
        let path = ["webhooks", app, token, "messages", "@original"];
        self.call(Method::DELETE, &path, false, Sent::Nothing)
            .await?;
        Ok(())
    }

    /// Another message for the same interaction.
    pub async fn follow_up(&self, app: &str, token: &str, body: &Value) -> Result<(), Failure> {
        let path = ["webhooks", app, token];
        self.call(Method::POST, &path, false, Sent::Json(body))
            .await?;
        Ok(())
    }

    async fn as_bot(
        &self,
        method: Method,
        path: &[&str],
        sent: Sent<'_>,
    ) -> Result<Value, Failure> {
        self.call(method, path, true, sent).await
    }

    /// One request, and a second one only when Discord said to wait a moment: that is the only
    /// answer which says that nothing was done and that trying again is right.
    async fn call(
        &self,
        method: Method,
        path: &[&str],
        as_bot: bool,
        sent: Sent<'_>,
    ) -> Result<Value, Failure> {
        for last in [false, true] {
            let once = self.once(method.clone(), path, as_bot, &sent);
            match tokio::time::timeout(self.limits.call, once).await {
                Ok(Once::Done(result)) => return result,
                Ok(Once::Wait(wait)) if !last && wait <= RATE_WAIT_MAX => {
                    tokio::time::sleep(wait).await;
                }
                Ok(Once::Wait(_)) => break,
                Err(_) => return Err(Failure::Unknown),
            }
        }
        Err(SLOW_DOWN)
    }

    async fn once(&self, method: Method, path: &[&str], as_bot: bool, sent: &Sent<'_>) -> Once {
        let mut url = self.base.0.clone();
        // Encodes each part, so nothing in an id or a token can change the address.
        url.path_segments_mut()
            .expect("an http address has a path")
            .extend(path);
        let mut request = self.client.request(method, url);
        if as_bot {
            request = request.header(AUTHORIZATION, self.bot.clone());
        }
        request = match sent {
            Sent::Nothing => request,
            Sent::Json(body) => request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string()),
            Sent::Chart { message, png } => {
                let image = Part::bytes(png.clone())
                    .file_name(IMAGE_NAME)
                    .mime_str("image/png")
                    .expect("a constant type");
                let message = Part::text(message.to_string())
                    .mime_str("application/json")
                    .expect("a constant type");
                let form = Form::new()
                    .part("payload_json", message)
                    .part("files[0]", image);
                request.multipart(form)
            }
        };
        let Ok(response) = request.send().await else {
            return Once::Done(Err(Failure::Unknown));
        };
        let status = response.status();
        let body = response.bytes().await;
        if status.is_success() {
            // Done, whatever came back.
            let value = body
                .ok()
                .and_then(|body| serde_json::from_slice(&body).ok());
            return Once::Done(Ok(value.unwrap_or(Value::Null)));
        }
        if status.is_server_error() {
            return Once::Done(Err(Failure::Unknown));
        }
        let said: Value = body
            .ok()
            .and_then(|body| serde_json::from_slice(&body).ok())
            .unwrap_or(Value::Null);
        if status.as_u16() == 429 {
            let wait = said["retry_after"]
                .as_f64()
                .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());
            return Once::Wait(wait.unwrap_or(Duration::MAX));
        }
        if status.as_u16() == 401 && as_bot {
            return Once::Done(Err(Failure::Unauthorized));
        }
        Once::Done(Err(Failure::Refused {
            status: status.as_u16(),
            code: said["code"].as_u64().unwrap_or(0),
        }))
    }
}

const SLOW_DOWN: Failure = Failure::Refused {
    status: 429,
    code: 0,
};

/// What became of one request.
enum Once {
    Done(Result<Value, Failure>),
    /// Not done: Discord asks to wait this long first.
    Wait(Duration),
}

fn text(value: &Value) -> Result<String, Failure> {
    value.as_str().map(str::to_string).ok_or(Failure::Unknown)
}
