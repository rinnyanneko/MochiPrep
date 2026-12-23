//! The RSS feed through the settings routes, read from its own port as a reader would.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::Request;
use axum::response::Response;
use http_body_util::BodyExt;
use mochi_server::config::config_from;
use mochi_server::runtime::VAULT_RESET_PHRASE;
use mochi_server::{app, AppState, RuntimeHandle, RuntimeOptions};
use mochi_vault::KdfParams;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tower::ServiceExt;

const RSS: &str = "/api/settings/notifications/rss";
const LINKS: &str = "/api/settings/notifications/rss/links";
const KEY: &str = "/api/settings/notifications/rss/key";
const SETTINGS: &str = "/api/settings/notifications";
const ROUTING: &str = "/api/settings/notifications/routing";
const EVENTS: [&str; 6] = [
    "agentPaused",
    "syncLost",
    "reconnectFailed",
    "positionChanged",
    "signalNew",
    "ipRefused",
];
const PASSWORD: &str = "mochi-master-password";

struct World {
    _dir: TempDir,
    path: PathBuf,
    api_port: Option<u16>,
    state: AppState,
}

fn start(path: &Path, api_port: Option<u16>) -> AppState {
    start_on(path, api_port, Ipv4Addr::LOCALHOST)
}

fn start_on(path: &Path, api_port: Option<u16>, host: Ipv4Addr) -> AppState {
    let mut options = RuntimeOptions::new(mochi_store::open_database(path).unwrap());
    options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 30);
    options.kdf = KdfParams {
        n: 1024,
        r: 8,
        p: 1,
    };
    options.api_port = api_port;
    options.rss_host = host;
    let config = config_from(|name| (name == "MOCHIPREP_PORT").then(|| "8787".into()));
    AppState::new(Arc::new(config), RuntimeHandle::start(options).unwrap())
}

impl World {
    async fn new(api_port: Option<u16>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let state = start(&path, api_port);
        World {
            _dir: dir,
            path,
            api_port,
            state,
        }
    }

    async fn restart(&mut self) {
        self.state.runtime.shutdown().await;
        self.state = start(&self.path, self.api_port);
    }

    async fn send(&self, method: &str, path: &str, body: Option<Value>) -> Response {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1:8787")
            .header("authorization", format!("Bearer {}", self.state.token))
            .header("content-type", "application/json")
            .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
            .unwrap();
        app(self.state.clone()).oneshot(request).await.unwrap()
    }

    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let answer = self.send(method, path, body).await;
        let status = answer.status().as_u16();
        let bytes = answer.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn ok(&self, method: &str, path: &str, body: Option<Value>) -> Value {
        let (status, answer) = self.call(method, path, body).await;
        assert_eq!(status, 200, "{method} {path}: {answer}");
        answer
    }

    async fn refused(&self, method: &str, path: &str, body: Option<Value>) -> String {
        let (status, answer) = self.call(method, path, body).await;
        assert_eq!(status, 400, "{method} {path}: {answer}");
        answer["error"].as_str().unwrap().to_string()
    }

    async fn turn_on(&self, port: u16) -> Value {
        self.ok("PUT", RSS, Some(json!({ "port": port }))).await
    }

    /// The link this computer reads the feed at.
    async fn link(&self) -> Link {
        let links = self.ok("GET", LINKS, None).await;
        let here = links["links"].as_array().unwrap().last().unwrap().clone();
        assert_eq!(here["network"], Value::Null);
        let url = here["url"].as_str().unwrap();
        let rest = url.strip_prefix("http://127.0.0.1:").unwrap();
        let (port, path) = rest.split_once('/').unwrap();
        Link {
            port: port.parse().unwrap(),
            path: format!("/{path}"),
        }
    }

    async fn pause(&self, agent: &'static str) {
        self.state
            .runtime
            .call(move |r| r.notify_agent_paused(agent, "no key"))
            .await
            .unwrap();
    }
}

struct Link {
    port: u16,
    path: String,
}

impl Link {
    fn key(&self) -> &str {
        self.path.strip_prefix("/rss/").unwrap()
    }

    /// The status and the text, or `None` when nothing listens there.
    async fn read(&self) -> Option<(u16, String)> {
        self.read_at(Ipv4Addr::LOCALHOST).await
    }

    async fn read_at(&self, host: Ipv4Addr) -> Option<(u16, String)> {
        let mut stream = TcpStream::connect((host, self.port)).await.ok()?;
        let head = format!("GET {} HTTP/1.1\r\nHost: feed.example\r\n\r\n", self.path);
        stream.write_all(head.as_bytes()).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        let status = answer.split(' ').nth(1).unwrap().parse().unwrap();
        Some((status, answer))
    }

    /// The entries' titles, newest first.
    async fn titles(&self) -> Vec<String> {
        let (status, text) = self.read().await.expect("the feed's port is open");
        assert_eq!(status, 200, "{text}");
        let entries = text.split("<item>").skip(1);
        entries
            .map(|entry| {
                let from = entry.find("<title>").unwrap() + "<title>".len();
                entry[from..entry.find("</title>").unwrap()].to_string()
            })
            .collect()
    }
}

async fn free_port() -> u16 {
    let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    probe.local_addr().unwrap().port()
}

#[tokio::test]
async fn it_is_off_until_turned_on_and_holds_what_is_sent_since() {
    let mut w = World::new(None).await;
    assert_eq!(w.ok("GET", SETTINGS, None).await["rss"], Value::Null);
    w.pause("Before").await;
    w.refused("GET", LINKS, None).await;
    w.refused("POST", KEY, None).await;

    let port = free_port().await;
    let on = w.turn_on(port).await;
    assert_eq!(on["rss"], json!({ "port": port, "problem": null }));
    let mut events: Vec<_> = on["routing"]["rss"].as_array().unwrap().clone();
    events.sort_by_key(|e| EVENTS.iter().position(|name| e == name));
    assert_eq!(json!(events), json!(EVENTS));
    let link = w.link().await;
    assert_eq!(link.port, port);
    assert!(link.titles().await.is_empty(), "nothing from before");

    w.pause("Scout <b>").await;
    w.pause("Momo").await;
    let (_, text) = link.read().await.unwrap();
    assert!(text.contains("Scout &amp;lt;b&amp;gt;"), "{text}");
    assert_eq!(link.titles().await.len(), 2);

    // The entries, the link and the port are kept over a restart.
    w.restart().await;
    assert_eq!(link.titles().await.len(), 2);
    assert_eq!(w.link().await.path, link.path);
    w.state.runtime.shutdown().await;
}

/// Served as the real server serves it, to this computer's own network addresses. Only on Linux:
/// the other systems' firewalls ask the person at the screen about a program that does this.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn every_link_it_gives_works() {
    let mut w = World::new(None).await;
    w.state.runtime.shutdown().await;
    w.state = start_on(&w.path, None, Ipv4Addr::UNSPECIFIED);
    w.turn_on(free_port().await).await;
    let link = w.link().await;
    let links = w.ok("GET", LINKS, None).await;
    for given in links["links"].as_array().unwrap() {
        let url = given["url"].as_str().unwrap();
        let end = format!(":{}{}", link.port, link.path);
        let host = url.strip_prefix("http://").unwrap().strip_suffix(&end);
        let read = link.read_at(host.unwrap().parse().unwrap()).await;
        assert_eq!(read.unwrap().0, 200, "{}", given["network"]);
    }
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn off_closes_it_and_forgets_everything() {
    let w = World::new(None).await;
    let before = w.ok("GET", SETTINGS, None).await["routing"].clone();
    let port = free_port().await;
    w.turn_on(port).await;
    w.pause("Scout").await;
    let old = w.link().await;
    assert_eq!(old.titles().await.len(), 1);

    let off = w.ok("DELETE", RSS, None).await;
    assert_eq!(off["rss"], Value::Null);
    assert_eq!(off["routing"], before, "no other event changed");
    assert!(old.read().await.is_none(), "the port is closed");
    w.pause("Unheard").await;

    // On again at once, on the same port: a new link, and none of the old entries.
    w.turn_on(port).await;
    let new = w.link().await;
    assert_ne!(new.path, old.path);
    assert!(new.titles().await.is_empty());
    assert_eq!(old.read().await.unwrap().0, 404);
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn only_the_chosen_events_are_added() {
    let w = World::new(None).await;
    w.turn_on(free_port().await).await;
    let link = w.link().await;
    let mut routing = w.ok("GET", SETTINGS, None).await["routing"].clone();
    routing["rss"] = json!(["syncLost"]);
    let saved = w.ok("PUT", ROUTING, Some(routing.clone())).await;
    assert_eq!(saved["routing"]["rss"], json!(["syncLost"]));
    w.pause("Scout").await;
    assert!(link.titles().await.is_empty());

    // An event that goes nowhere else is still sent to the feed.
    routing["rss"] = json!(["agentPaused"]);
    routing["agentPaused"] = json!({ "desktop": "off", "discord": "off" });
    w.ok("PUT", ROUTING, Some(routing.clone())).await;
    w.pause("Scout").await;
    assert_eq!(link.titles().await.len(), 1);

    // Moving it keeps the choice, and a page from before it was turned off cannot bring it back.
    let port = free_port().await;
    let moved = w.turn_on(port).await;
    assert_eq!(moved["routing"]["rss"], json!(["agentPaused"]));
    w.ok("DELETE", RSS, None).await;
    let stale = w.ok("PUT", ROUTING, Some(routing.clone())).await;
    assert_eq!(stale["routing"]["rss"], Value::Null);
    routing["rss"] = json!(["noSuchEvent"]);
    w.refused("PUT", ROUTING, Some(routing)).await;
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn a_page_from_before_it_was_turned_on_switches_none_of_its_events_off() {
    let w = World::new(None).await;
    let mut routing = w.ok("GET", SETTINGS, None).await["routing"].clone();
    assert_eq!(routing["rss"], Value::Null);
    w.turn_on(free_port().await).await;

    routing["agentPaused"] = json!({ "desktop": "off", "discord": "off" });
    let saved = w.ok("PUT", ROUTING, Some(routing.clone())).await;
    assert_eq!(saved["routing"]["agentPaused"], routing["agentPaused"]);
    let events = saved["routing"]["rss"].as_array().map(Vec::len);
    assert_eq!(events, Some(EVENTS.len()));

    // Switching the last one off is said in so many words, and stays.
    routing["rss"] = json!([]);
    let none = w.ok("PUT", ROUTING, Some(routing.clone())).await;
    assert_eq!(none["routing"]["rss"], Value::Null);
    let again = w.ok("PUT", ROUTING, Some(none["routing"].clone())).await;
    assert_eq!(again["routing"]["rss"], Value::Null);
    w.state.runtime.shutdown().await;
}

/// A version without the feed resets a forgotten password without its entries.
#[tokio::test]
async fn turned_on_it_holds_nothing_left_from_another_time() {
    let w = World::new(None).await;
    w.state
        .runtime
        .call(|r| mochi_store::add_rss_item(r.connection(), 1000, "Old", "b", 100).unwrap())
        .await
        .unwrap();
    w.turn_on(free_port().await).await;
    let link = w.link().await;
    assert!(link.titles().await.is_empty());
    w.pause("Scout").await;
    assert_eq!(link.titles().await.len(), 1);
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn a_browser_is_told_not_to_keep_the_links() {
    let w = World::new(None).await;
    w.turn_on(free_port().await).await;
    let answer = w.send("GET", LINKS, None).await;
    assert_eq!(answer.status(), 200);
    let kept = answer.headers().get("cache-control");
    assert_eq!(kept.map(|v| v.to_str().unwrap()), Some("no-store"));
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn a_new_link_and_a_new_port_replace_the_old_ones() {
    let w = World::new(None).await;
    w.turn_on(free_port().await).await;
    w.pause("Scout").await;
    let first = w.link().await;
    w.ok("POST", KEY, None).await;
    let second = w.link().await;
    assert_eq!(second.port, first.port);
    assert_eq!(first.read().await.unwrap().0, 404);
    assert_eq!(second.titles().await.len(), 1, "the entries stay");

    let port = free_port().await;
    w.turn_on(port).await;
    let third = w.link().await;
    assert_eq!((third.port, &third.path), (port, &second.path));
    assert_eq!(third.titles().await.len(), 1);
    // And back at once.
    w.turn_on(first.port).await;
    assert_eq!(second.titles().await.len(), 1);
    assert!(third.read().await.is_none());
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn unreadable_entries_keep_no_old_link_and_pass_no_test() {
    let w = World::new(None).await;
    w.turn_on(free_port().await).await;
    w.pause("Scout").await;
    let old = w.link().await;
    w.state
        .runtime
        .call(|r| {
            r.connection()
                .execute_batch("DROP TABLE rss_items")
                .unwrap()
        })
        .await
        .unwrap();
    w.ok("POST", KEY, None).await;
    assert_eq!(old.read().await.unwrap().0, 404);
    assert_eq!(w.link().await.titles().await.len(), 1, "what it last held");
    let sent = w.ok("POST", "/api/settings/notifications/test", None).await;
    let failed = json!([{
        "channel": "rss", "ok": false, "error": "the entry could not be saved"
    }]);
    assert_eq!(sent, failed);
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn a_port_it_cannot_have_is_refused_in_words() {
    let api = free_port().await;
    let w = World::new(Some(api)).await;
    let own = w.refused("PUT", RSS, Some(json!({ "port": api }))).await;
    assert!(own.contains("MochiPrep itself runs on"), "{own}");
    for bad in [
        json!(0),
        json!(80),
        json!(70000),
        json!("8788"),
        json!(null),
    ] {
        let told = w.refused("PUT", RSS, Some(json!({ "port": bad }))).await;
        assert_eq!(told, "Choose a port from 1024 to 65535");
    }
    // Taken on this computer's address alone, which Windows would let another program share.
    let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let taken = other.local_addr().unwrap().port();
    let told = w.refused("PUT", RSS, Some(json!({ "port": taken }))).await;
    assert!(told.contains("already used"), "{told}");
    assert_eq!(w.ok("GET", SETTINGS, None).await["rss"], Value::Null);

    // One already running stays where it is.
    w.turn_on(free_port().await).await;
    let link = w.link().await;
    w.refused("PUT", RSS, Some(json!({ "port": taken }))).await;
    assert!(link.titles().await.is_empty());
    assert_eq!(w.link().await.port, link.port);
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn a_port_taken_at_start_is_said_and_stops_nothing_else() {
    let mut w = World::new(None).await;
    let port = free_port().await;
    w.turn_on(port).await;
    w.state.runtime.shutdown().await;
    let other = loop {
        // The feed's own listener may take a moment to end.
        if let Ok(other) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            break other;
        }
        tokio::task::yield_now().await;
    };
    w.state = start(&w.path, None);
    let settings = w.ok("GET", SETTINGS, None).await;
    assert_eq!(settings["rss"]["port"], port);
    let problem = settings["rss"]["problem"].as_str().unwrap();
    assert!(problem.contains("already used"), "{problem}");
    let test = "/api/settings/notifications/test";
    let sent = w.ok("POST", test, None).await;
    assert_eq!(sent[0]["channel"], "rss");
    assert_eq!(
        (&sent[0]["ok"], &sent[0]["error"]),
        (&json!(false), &json!(problem))
    );

    // The same port again, once it is free, is a way out.
    drop(other);
    let on = w.turn_on(port).await;
    assert_eq!(on["rss"]["problem"], Value::Null);
    let link = w.link().await;
    assert_eq!(link.titles().await.len(), 1, "the test entry was kept");
    let sent = w.ok("POST", test, None).await;
    assert_eq!(
        sent,
        json!([{ "channel": "rss", "ok": true, "error": null }])
    );
    assert_eq!(link.titles().await.len(), 2);
    w.state.runtime.shutdown().await;
}

#[tokio::test]
async fn a_master_password_locks_it() {
    let mut w = World::new(None).await;
    w.turn_on(free_port().await).await;
    w.pause("Scout").await;
    let link = w.link().await;
    let rt = w.state.runtime.clone();
    rt.enable_vault(PASSWORD.into()).await.unwrap();
    assert_eq!(link.titles().await.len(), 1, "still on");
    rt.call(|r| mochi_store::scrub(r.connection()).unwrap())
        .await
        .unwrap();
    let file = std::fs::read(&w.path).unwrap();
    let key = link.key().as_bytes();
    assert!(!file.windows(key.len()).any(|part| part == key), "sealed");

    w.restart().await;
    assert!(link.read().await.is_none(), "locked");
    let locked = w.ok("GET", SETTINGS, None).await;
    assert_eq!(locked["rss"], json!({ "port": null, "problem": null }));
    assert_eq!(
        (&locked["locked"], &locked["unreadable"]),
        (&json!(true), &json!([]))
    );
    w.pause("Unheard").await;
    w.refused("GET", LINKS, None).await;
    w.refused("PUT", RSS, Some(json!({ "port": link.port })))
        .await;
    let routing = locked["routing"].clone();
    let saved = w.ok("PUT", ROUTING, Some(routing.clone())).await;
    assert_eq!(saved["routing"], routing, "its events outlast the lock");

    let rt = w.state.runtime.clone();
    rt.unlock(PASSWORD.into()).await.unwrap();
    assert_eq!(link.titles().await.len(), 1);
    rt.disable_vault(PASSWORD.into()).await.unwrap();
    assert_eq!(link.titles().await.len(), 1);

    // Resetting the vault deletes the link, so the entries and events go too.
    rt.enable_vault(PASSWORD.into()).await.unwrap();
    rt.reset_vault(VAULT_RESET_PHRASE.into()).await.unwrap();
    let reset = w.ok("GET", SETTINGS, None).await;
    assert_eq!(
        (&reset["rss"], &reset["routing"]["rss"]),
        (&Value::Null, &Value::Null)
    );
    w.turn_on(link.port).await;
    assert!(w.link().await.titles().await.is_empty());
    rt.shutdown().await;
}

#[tokio::test]
async fn the_key_is_shown_only_with_the_links() {
    let w = World::new(None).await;
    let on = w.turn_on(free_port().await).await;
    let link = w.link().await;
    let key = link.key().to_string();
    assert_eq!(key.len(), 22);
    let settings = w.ok("GET", SETTINGS, None).await;
    let renewed = w.ok("PUT", RSS, Some(json!({ "port": link.port }))).await;
    for answer in [on, settings, renewed] {
        assert!(!answer.to_string().contains(&key), "{answer}");
    }
    let text = format!("could not read /rss/{key}");
    let told = w
        .state
        .runtime
        .call(move |r| r.redact(&text))
        .await
        .unwrap();
    assert!(!told.contains(&key), "{told}");
    // The API's guard covers the routes, and the feed's port has none of them.
    for path in [SETTINGS, LINKS] {
        let request = Request::builder()
            .uri(path)
            .header("host", "127.0.0.1:8787")
            .body(Body::empty())
            .unwrap();
        let answer = app(w.state.clone()).oneshot(request).await.unwrap();
        assert_eq!(answer.status(), 401, "{path}");
        let on_the_feed = Link {
            port: link.port,
            path: path.into(),
        };
        assert_eq!(on_the_feed.read().await.unwrap().0, 404);
    }
    w.state.runtime.shutdown().await;
}
