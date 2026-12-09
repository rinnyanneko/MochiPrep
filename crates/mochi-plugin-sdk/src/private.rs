//! A session's private WebSocket: it only says *when* the account changed, so the core can sync
//! sooner than its regular 5 s. Nothing it carries is read as orders, positions or balances: the
//! core's REST sync stays the one way the account is read, and a stream that is down, refused or
//! pointed at the wrong host only leaves the core on its regular sync.
//!
//! [`run`] keeps the socket open for the session's life: it dials, logs in, subscribes, answers
//! keep-alives, and redials with backoff. Each exchange's [`PrivateStream`] knows only its URL,
//! frames and messages. What this logs never includes a URL or a frame: both can hold a listen
//! key or a signature.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time::{interval_at, sleep, timeout, Instant, MissedTickBehavior};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{client_async_tls_with_config, Connector};

pub use mochi_exchange::venue::BoxFuture;

use crate::feed::{backoff, HANDSHAKE_TIMEOUT_MS, PING_EVERY, SILENCE_LIMIT};

/// How long a login may take to be answered.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(10);
/// A socket that stayed up this long was healthy: the next redial starts from the first backoff.
const HEALTHY_AFTER: Duration = Duration::from_secs(60);
/// Without client pings (Binance pings us instead), silence is only suspicious after this long.
const QUIET_LIMIT: Duration = Duration::from_secs(600);
/// A refused login waits this long before trying again: the key is wrong or lacks a right, and
/// hammering the exchange would not change that.
const REFUSED_WAIT: Duration = Duration::from_secs(300);

/// Tells the core a session's account changed. Cheap to clone; many calls before the core is
/// told collapse into one.
#[derive(Clone, Default)]
pub struct AccountChanged(Arc<Notify>);

impl AccountChanged {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn notify(&self) {
        self.0.notify_one();
    }

    /// Waits for the next [`AccountChanged::notify`] (or one made while nobody waited).
    pub async fn changed(&self) {
        self.0.notified().await;
    }
}

/// What a message says about a login frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Login {
    /// Not about the login.
    Other,
    Accepted,
    Refused,
}

/// One exchange's private stream.
pub trait PrivateStream: Send + Sync + 'static {
    /// The socket to dial. Binance first asks REST for a listen key, so this may fail.
    fn url(&self) -> BoxFuture<'_, Result<String, &'static str>>;

    /// The login frame, built fresh (exchanges sign a timestamp). None when the URL itself
    /// names the account.
    fn login(&self) -> Option<String> {
        None
    }

    /// What `raw` says about the login.
    fn login_reply(&self, _raw: &str) -> Login {
        Login::Other
    }

    /// The frames that subscribe to the account's orders, positions and balance.
    fn subscribe(&self) -> Vec<String> {
        Vec::new()
    }

    /// Whether `raw` reports an account change (as opposed to an acknowledgement or a pong).
    fn is_update(&self, raw: &str) -> bool;

    /// Whether `raw` says the socket will carry nothing more (Binance's expired listen key), so
    /// it is redialled at once instead of after the silence limit.
    fn is_closed(&self, _raw: &str) -> bool {
        false
    }

    /// The text frame to send every [`PING_EVERY`]. None when the exchange pings instead.
    fn ping(&self) -> Option<&'static str> {
        None
    }

    /// How often [`PrivateStream::keep_alive`] runs. None when nothing needs extending.
    fn keep_alive_every(&self) -> Option<Duration> {
        None
    }

    /// Extends whatever keeps the stream open (Binance's listen key).
    fn keep_alive(&self) -> BoxFuture<'_, Result<(), &'static str>> {
        Box::pin(async { Ok(()) })
    }
}

/// Why a socket ended.
#[derive(Debug, PartialEq, Eq)]
enum Ended {
    Failed(&'static str),
    Refused,
}

/// Keeps `stream`'s socket open until the future is dropped, calling `changed` on every update
/// and after every (re)connect, since anything could have happened while it was down.
pub async fn run<S: PrivateStream>(stream: S, changed: AccountChanged, program: &'static str) {
    run_with(
        stream,
        Arc::new(mochi_exchange::http::tls_config()),
        changed,
        program,
    )
    .await;
}

async fn run_with<S: PrivateStream>(
    stream: S,
    tls: Arc<rustls::ClientConfig>,
    changed: AccountChanged,
    program: &'static str,
) {
    let mut attempt = 0u32;
    loop {
        let started = Instant::now();
        let wait = match serve(&stream, &tls, &changed).await {
            Ended::Refused => {
                eprintln!("{program}: the private stream refused the login; retrying later");
                REFUSED_WAIT
            }
            Ended::Failed(reason) => {
                if started.elapsed() >= HEALTHY_AFTER {
                    attempt = 0;
                }
                eprintln!("{program}: private stream: {reason}; reconnecting");
                let wait = backoff(attempt);
                attempt = attempt.saturating_add(1);
                wait
            }
        };
        sleep(wait).await;
    }
}

async fn serve<S: PrivateStream>(
    stream: &S,
    tls: &Arc<rustls::ClientConfig>,
    changed: &AccountChanged,
) -> Ended {
    let url = match stream.url().await {
        Ok(url) => url,
        Err(reason) => return Ended::Failed(reason),
    };
    let open = async {
        let parsed = url::Url::parse(&url).map_err(|_| "unusable URL")?;
        let host = parsed.host_str().ok_or("unusable URL")?.to_string();
        let port = parsed.port_or_known_default().ok_or("unusable URL")?;
        let tcp = TcpStream::connect((host.as_str(), port))
            .await
            .map_err(|_| "could not connect")?;
        let _ = tcp.set_nodelay(true);
        let connector = Connector::Rustls(tls.clone());
        client_async_tls_with_config(url.as_str(), tcp, None, Some(connector))
            .await
            .map(|(socket, _)| socket)
            .map_err(|_| "WebSocket error")
    };
    let socket = match timeout(Duration::from_millis(HANDSHAKE_TIMEOUT_MS), open).await {
        Ok(Ok(socket)) => socket,
        Ok(Err(reason)) => return Ended::Failed(reason),
        Err(_) => return Ended::Failed("WebSocket handshake timed out"),
    };
    let (mut sink, mut source) = socket.split();

    if let Some(login) = stream.login() {
        if sink.send(Message::text(login)).await.is_err() {
            return Ended::Failed("WebSocket error");
        }
        let answered = timeout(LOGIN_TIMEOUT, async {
            while let Some(message) = source.next().await {
                match message {
                    Ok(Message::Text(text)) => match stream.login_reply(text.as_str()) {
                        Login::Accepted => return Ok(()),
                        Login::Refused => return Err(Ended::Refused),
                        Login::Other => {}
                    },
                    Ok(Message::Close(_)) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            Err(Ended::Failed("closed during login"))
        })
        .await;
        match answered {
            Ok(Ok(())) => {}
            Ok(Err(ended)) => return ended,
            Err(_) => return Ended::Failed("login timed out"),
        }
    }
    for frame in stream.subscribe() {
        if sink.send(Message::text(frame)).await.is_err() {
            return Ended::Failed("WebSocket error");
        }
    }
    // Anything may have changed while the socket was down.
    changed.notify();

    let ping = stream.ping();
    let silence_limit = if ping.is_some() {
        SILENCE_LIMIT
    } else {
        QUIET_LIMIT
    };
    let mut pings = interval_at(Instant::now() + PING_EVERY, PING_EVERY);
    pings.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // Without a keep-alive the timer is set a year out, which never comes in a socket's life.
    let keep_every = stream
        .keep_alive_every()
        .unwrap_or(Duration::from_secs(365 * 24 * 3600));
    let mut keeps = interval_at(Instant::now() + keep_every, keep_every);
    keeps.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last_heard = Instant::now();
    loop {
        tokio::select! {
            message = source.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    last_heard = Instant::now();
                    if stream.is_closed(text.as_str()) {
                        return Ended::Failed("the exchange ended the stream");
                    }
                    if stream.is_update(text.as_str()) {
                        changed.notify();
                    }
                }
                Some(Ok(Message::Close(_))) | None => return Ended::Failed("closed"),
                Some(Ok(_)) => last_heard = Instant::now(),
                Some(Err(_)) => return Ended::Failed("WebSocket error"),
            },
            _ = pings.tick(), if ping.is_some() => {
                if sink.send(Message::text(ping.unwrap_or_default())).await.is_err() {
                    return Ended::Failed("WebSocket error");
                }
            },
            _ = keeps.tick() => {
                if let Err(reason) = stream.keep_alive().await {
                    return Ended::Failed(reason);
                }
            },
            _ = sleep(silence_limit.saturating_sub(last_heard.elapsed())) => {
                return Ended::Failed("silent");
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    struct Fake {
        url: String,
        login: bool,
    }

    impl PrivateStream for Fake {
        fn url(&self) -> BoxFuture<'_, Result<String, &'static str>> {
            let url = self.url.clone();
            Box::pin(async move { Ok(url) })
        }
        fn login(&self) -> Option<String> {
            self.login.then(|| "login".to_string())
        }
        fn login_reply(&self, raw: &str) -> Login {
            match raw {
                "welcome" => Login::Accepted,
                "go away" => Login::Refused,
                _ => Login::Other,
            }
        }
        fn subscribe(&self) -> Vec<String> {
            vec!["subscribe".into()]
        }
        fn is_update(&self, raw: &str) -> bool {
            raw == "order filled"
        }
    }

    fn tls() -> Arc<rustls::ClientConfig> {
        Arc::new(mochi_exchange::http::tls_config())
    }

    /// A server that records what it was sent and answers each socket from `script`.
    async fn server(
        script: Vec<(&'static str, Vec<&'static str>)>,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(tcp).await.unwrap();
            for (expect, answers) in script {
                let Some(Ok(Message::Text(text))) = socket.next().await else {
                    return;
                };
                log.lock().unwrap().push(text.to_string());
                assert_eq!(text.as_str(), expect);
                for answer in answers {
                    socket.send(Message::text(answer)).await.unwrap();
                }
            }
            // Keep the socket open so the stream stays up.
            std::future::pending::<()>().await;
        });
        (url, seen)
    }

    #[tokio::test]
    async fn logs_in_subscribes_and_reports_updates_only() {
        let (url, seen) = server(vec![
            ("login", vec!["hello", "welcome"]),
            ("subscribe", vec!["subscribed", "order filled"]),
        ])
        .await;
        let changed = AccountChanged::new();
        let task = tokio::spawn(run_with(
            Fake { url, login: true },
            tls(),
            changed.clone(),
            "test",
        ));
        // Once on connect, once for the fill; both may collapse into one.
        timeout(Duration::from_secs(5), changed.changed())
            .await
            .unwrap();
        timeout(Duration::from_secs(5), async {
            while seen.lock().unwrap().len() < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(*seen.lock().unwrap(), ["login", "subscribe"]);
        task.abort();
    }

    #[tokio::test]
    async fn a_refused_login_subscribes_to_nothing() {
        let (url, seen) = server(vec![("login", vec!["go away"])]).await;
        let stream = Fake { url, login: true };
        let ended = serve(&stream, &tls(), &AccountChanged::new()).await;
        assert_eq!(ended, Ended::Refused);
        assert_eq!(*seen.lock().unwrap(), ["login"]);
    }

    #[tokio::test]
    async fn an_unreachable_host_fails_without_naming_it() {
        let stream = Fake {
            url: "ws://127.0.0.1:9/private".into(),
            login: false,
        };
        let ended = serve(&stream, &tls(), &AccountChanged::new()).await;
        assert_eq!(ended, Ended::Failed("could not connect"));
    }
}
