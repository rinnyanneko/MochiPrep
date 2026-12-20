//! The one connection to Discord's gateway, over which commands and button presses arrive.
//!
//! It is kept until dropped: resumed where it can be, so nothing said meanwhile is missed, and
//! started anew where it cannot. It ends by itself only when Discord will never accept it.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mochi_plugin_sdk::feed::backoff;
use mochi_plugin_sdk::integration::tls_config;
use reqwest::Url;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::{sleep, sleep_until, timeout, Instant};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{client_async_tls_with_config, Connector, MaybeTlsStream, WebSocketStream};
use zeroize::Zeroizing;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const QUERY: &str = "v=10&encoding=json";
/// For each step of opening: the connection, and Discord's first message.
const OPEN_LIMIT: Duration = Duration::from_secs(10);
/// A connection that lived this long starts the waits over.
const HEALTHY: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);
/// Discord allows 1000 identifies a day, then resets the token: past this many in an hour they
/// are spaced out.
const IDENTIFIES_AN_HOUR: usize = 10;
const IDENTIFY_GAP: Duration = Duration::from_secs(120);
/// Resumes that fail in a row before starting a new session.
const RESUMES: u32 = 3;
/// Closing with 1000 or 1001 would end the session, and this must not.
const CLOSE: u16 = 4000;

pub const BAD_TOKEN: &str = "Discord does not accept this bot token";
const BAD_PLUGIN: &str =
    "Discord does not accept this version of the plugin. Check MochiPrep for an update.";

/// Where the gateway is: Discord's, or a fake on this computer in a test build.
#[derive(Clone)]
pub struct GatewayAddress {
    url: Url,
    #[cfg(feature = "fake")]
    fake: bool,
}

impl GatewayAddress {
    pub fn discord() -> Self {
        GatewayAddress {
            url: Url::parse("wss://gateway.discord.gg/").expect("a constant address"),
            #[cfg(feature = "fake")]
            fake: false,
        }
    }

    /// `None` for anything but a plain socket to this computer.
    #[cfg(feature = "fake")]
    pub fn fake(url: &str) -> Option<Self> {
        let url = Url::parse(url).ok().filter(is_local)?;
        Some(GatewayAddress { url, fake: true })
    }

    /// Where to resume, if Discord named an address of its own. The token goes there.
    fn resume(&self, given: &str) -> Option<Url> {
        let url = Url::parse(given).ok()?;
        #[cfg(feature = "fake")]
        if self.fake {
            return is_local(&url).then_some(url);
        }
        let host = url.host_str()?;
        let theirs = host == "discord.gg" || host.ends_with(".discord.gg");
        let plain = url.username().is_empty() && url.password().is_none() && url.port().is_none();
        (url.scheme() == "wss" && theirs && plain).then_some(url)
    }

    /// A fake needs no patience.
    fn patience(&self, wait: Duration) -> Duration {
        #[cfg(feature = "fake")]
        if self.fake {
            return wait / 50;
        }
        wait
    }
}

#[cfg(feature = "fake")]
fn is_local(url: &Url) -> bool {
    url.scheme() == "ws" && url.host_str() == Some("127.0.0.1")
}

pub enum Signal {
    /// Connected, and interactions will arrive.
    Ready,
    /// Not connected; trying again.
    Lost,
    /// Discord will not accept this. Nothing follows.
    Refused(&'static str),
    /// Someone gave a command or pressed a button.
    Interaction(Value),
}

/// When to try again.
#[derive(Default)]
struct Pace {
    /// Connections since the last healthy one.
    tries: u32,
    /// When this process identified within the last hour, oldest first.
    identified: VecDeque<Duration>,
}

impl Pace {
    /// How long to wait at `now` before connecting, `identify` when that starts a new session.
    fn wait(&mut self, now: Duration, identify: bool) -> Duration {
        let mut wait = match self.tries {
            0 => Duration::ZERO,
            tries => backoff(tries - 1),
        };
        self.tries = self.tries.saturating_add(1);
        if identify {
            self.identified.retain(|at| *at + HOUR > now);
            if self.identified.len() >= IDENTIFIES_AN_HOUR {
                let last = self.identified.back().copied().unwrap_or_default();
                wait = wait.max((last + IDENTIFY_GAP).saturating_sub(now));
            }
            self.identified.push_back(now + wait);
        }
        wait
    }

    fn lived(&mut self, how_long: Duration) {
        if how_long >= HEALTHY {
            self.tries = 0;
        }
    }
}

struct Session {
    id: String,
    url: Url,
    seq: Option<u64>,
}

/// Why a connection ended.
enum End {
    /// It can be resumed.
    Lost,
    /// The session is gone too.
    Forgotten,
    Refused(&'static str),
    /// Nobody listens any more.
    Unwanted,
}

/// Keeps the connection until dropped. Ends by itself only after [`Signal::Refused`].
pub async fn run(address: GatewayAddress, token: Zeroizing<String>, out: mpsc::Sender<Signal>) {
    let tls = Connector::Rustls(Arc::new(tls_config()));
    let started = Instant::now();
    let mut pace = Pace::default();
    let mut session: Option<Session> = None;
    let mut failed_resumes = 0;
    loop {
        if failed_resumes >= RESUMES {
            session = None;
        }
        let resuming = session.is_some();
        sleep(address.patience(pace.wait(started.elapsed(), !resuming))).await;
        let began = Instant::now();
        let mut connection = Connection {
            address: &address,
            token: &token,
            out: &out,
            session: &mut session,
            ready: false,
        };
        let end = connection.run(tls.clone()).await;
        let ready = connection.ready;
        failed_resumes = if ready || !resuming {
            0
        } else {
            failed_resumes + 1
        };
        if ready {
            pace.lived(began.elapsed());
        }
        let signal = match end {
            End::Unwanted => return,
            End::Refused(text) => Signal::Refused(text),
            End::Lost | End::Forgotten => Signal::Lost,
        };
        let last = matches!(signal, Signal::Refused(_));
        if out.send(signal).await.is_err() || last {
            return;
        }
        if matches!(end, End::Forgotten) {
            session = None;
            // Discord asks for a random 1 to 5 seconds before identifying again.
            let wait = Duration::from_secs_f64(1.0 + 4.0 * rand::random::<f64>());
            sleep(address.patience(wait)).await;
        }
    }
}

struct Connection<'a> {
    address: &'a GatewayAddress,
    token: &'a str,
    out: &'a mpsc::Sender<Signal>,
    session: &'a mut Option<Session>,
    ready: bool,
}

impl Connection<'_> {
    async fn run(&mut self, tls: Connector) -> End {
        let resume = self.session.as_ref().map(|session| session.url.clone());
        let mut url = resume.unwrap_or_else(|| self.address.url.clone());
        url.set_query(Some(QUERY));
        let Ok(Some(mut socket)) = timeout(OPEN_LIMIT, open(&url, tls)).await else {
            return End::Lost;
        };
        let Ok(hello) = timeout(OPEN_LIMIT, hello(&mut socket)).await else {
            return End::Lost;
        };
        let interval = match hello {
            Ok(interval) => interval,
            Err(end) => return end,
        };
        if say(&mut socket, &self.greeting()).await.is_err() {
            return End::Lost;
        }

        // Spread out, so that bots do not all beat at once when Discord comes back.
        let mut beat = Instant::now() + interval.mul_f64(rand::random());
        let mut heard = true;
        loop {
            let message = tokio::select! {
                () = sleep_until(beat) => {
                    if !heard {
                        return hang_up(socket).await;
                    }
                    heard = false;
                    beat = Instant::now() + interval;
                    if say(&mut socket, &self.heartbeat()).await.is_err() {
                        return End::Lost;
                    }
                    continue;
                }
                message = socket.next() => message,
            };
            let message = match message {
                Some(Ok(Message::Text(text))) => text,
                Some(Ok(Message::Close(frame))) => return ended(frame),
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => return End::Lost,
            };
            // Never logged: it holds interaction tokens.
            let Ok(message) = serde_json::from_str::<Value>(&message) else {
                continue;
            };
            match message["op"].as_u64() {
                Some(0) => {
                    if !self.event(message).await {
                        return End::Unwanted;
                    }
                }
                Some(1) => {
                    if say(&mut socket, &self.heartbeat()).await.is_err() {
                        return End::Lost;
                    }
                }
                Some(7) => return hang_up(socket).await,
                Some(9) => {
                    let end = hang_up(socket).await;
                    return if message["d"] == true {
                        end
                    } else {
                        End::Forgotten
                    };
                }
                Some(11) => heard = true,
                _ => {}
            }
        }
    }

    /// `false` once nobody listens.
    async fn event(&mut self, mut message: Value) -> bool {
        if let (Some(session), Some(seq)) = (self.session.as_mut(), message["s"].as_u64()) {
            session.seq = Some(seq);
        }
        let signal = match message["t"].as_str() {
            Some("READY") => {
                let data = &message["d"];
                let resume = data["resume_gateway_url"].as_str();
                let url = resume.and_then(|url| self.address.resume(url));
                *self.session = data["session_id"].as_str().map(|id| Session {
                    id: id.to_string(),
                    url: url.unwrap_or_else(|| self.address.url.clone()),
                    seq: message["s"].as_u64(),
                });
                self.ready = true;
                Signal::Ready
            }
            Some("RESUMED") => {
                self.ready = true;
                Signal::Ready
            }
            Some("INTERACTION_CREATE") => Signal::Interaction(message["d"].take()),
            _ => return true,
        };
        self.out.send(signal).await.is_ok()
    }

    /// Resumes the session there is, or asks for a new one. No intents: interactions come
    /// without any, and nothing else is of use.
    fn greeting(&self) -> Value {
        match &self.session {
            Some(session) => json!({
                "op": 6,
                "d": { "token": self.token, "session_id": session.id, "seq": session.seq },
            }),
            None => json!({
                "op": 2,
                "d": {
                    "token": self.token,
                    "intents": 0,
                    "properties": {
                        "os": std::env::consts::OS,
                        "browser": "mochiprep",
                        "device": "mochiprep",
                    },
                },
            }),
        }
    }

    fn heartbeat(&self) -> Value {
        json!({ "op": 1, "d": self.session.as_ref().and_then(|session| session.seq) })
    }
}

async fn open(url: &Url, tls: Connector) -> Option<Socket> {
    let stream = TcpStream::connect((url.host_str()?, url.port_or_known_default()?));
    let stream = stream.await.ok()?;
    let opened = client_async_tls_with_config(url.as_str(), stream, None, Some(tls)).await;
    opened.ok().map(|(socket, _)| socket)
}

/// Waits for Discord's first message, which says how often to beat.
async fn hello(socket: &mut Socket) -> Result<Duration, End> {
    loop {
        let message = match socket.next().await {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Close(frame))) => return Err(ended(frame)),
            Some(Ok(_)) => continue,
            Some(Err(_)) | None => return Err(End::Lost),
        };
        let message: Value = serde_json::from_str(&message).unwrap_or_default();
        let interval = message["d"]["heartbeat_interval"].as_u64();
        if let (Some(10), Some(ms @ 1..)) = (message["op"].as_u64(), interval) {
            return Ok(Duration::from_millis(ms).min(HOUR));
        }
    }
}

async fn say(socket: &mut Socket, message: &Value) -> Result<(), ()> {
    let sent = socket.send(Message::text(message.to_string()));
    match timeout(OPEN_LIMIT, sent).await {
        Ok(Ok(())) => Ok(()),
        _ => Err(()),
    }
}

/// Closes the socket and leaves the session to be resumed.
async fn hang_up(mut socket: Socket) -> End {
    let frame = CloseFrame {
        code: CLOSE.into(),
        reason: "".into(),
    };
    // The other side may be gone already, so it is not waited for.
    let _ = timeout(
        Duration::from_secs(1),
        socket.send(Message::Close(Some(frame))),
    )
    .await;
    End::Lost
}

fn ended(frame: Option<CloseFrame>) -> End {
    match frame.map(|frame| u16::from(frame.code)) {
        Some(4004) => End::Refused(BAD_TOKEN),
        Some(4010..=4014) => End::Refused(BAD_PLUGIN),
        Some(4007 | 4009) => End::Forgotten,
        _ => End::Lost,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resume_address_elsewhere_is_ignored() {
        let address = GatewayAddress::discord();
        for theirs in [
            "wss://gateway-us-east1-b.discord.gg",
            "wss://gateway.discord.gg/",
        ] {
            assert!(address.resume(theirs).is_some(), "{theirs}");
        }
        for elsewhere in [
            "wss://evil.example",
            "ws://gateway.discord.gg",
            "wss://discord.gg.evil.example",
            "wss://evildiscord.gg",
            "wss://gateway.discord.gg@evil.example",
            "wss://user@gateway.discord.gg",
            "wss://gateway.discord.gg:8443",
            "ws://127.0.0.1:1",
            "nonsense",
        ] {
            assert!(address.resume(elsewhere).is_none(), "{elsewhere}");
        }
    }

    #[cfg(feature = "fake")]
    #[test]
    fn a_fake_is_only_on_this_computer() {
        assert!(GatewayAddress::fake("ws://127.0.0.1:8/gateway").is_some());
        for elsewhere in [
            "wss://gateway.discord.gg",
            "ws://127.0.0.1.evil.example",
            "ws://127.0.0.1@evil.example",
        ] {
            assert!(GatewayAddress::fake(elsewhere).is_none(), "{elsewhere}");
        }
    }

    #[test]
    fn identifies_stay_under_the_daily_limit() {
        // Every connection drops the moment it is ready.
        let mut pace = Pace::default();
        let (mut now, mut identifies) = (Duration::ZERO, 0);
        let day = HOUR * 24;
        loop {
            now += pace.wait(now, true);
            if now >= day {
                break;
            }
            identifies += 1;
            pace.lived(Duration::ZERO);
        }
        assert!((600..1000).contains(&identifies), "{identifies}");

        // Nor do connections that live a minute get around it.
        let mut pace = Pace::default();
        let (mut now, mut identifies) = (Duration::ZERO, 0);
        while now < day {
            now += pace.wait(now, true) + HEALTHY;
            identifies += 1;
            pace.lived(HEALTHY);
        }
        assert!(identifies < 1000, "{identifies}");
    }

    #[test]
    fn a_healthy_connection_starts_the_waits_over() {
        let mut pace = Pace::default();
        let wait = |pace: &mut Pace| pace.wait(Duration::ZERO, false).as_secs();
        assert_eq!([(); 4].map(|()| wait(&mut pace)), [0, 1, 2, 4]);
        pace.lived(Duration::from_secs(59));
        assert_eq!(wait(&mut pace), 8);
        pace.lived(HEALTHY);
        assert_eq!([(); 2].map(|()| wait(&mut pace)), [0, 1]);
    }
}
