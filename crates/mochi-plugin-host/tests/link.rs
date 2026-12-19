use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use mochi_domain::{Environment, OrderSide};
use mochi_exchange::venue::{
    VenueAdapter, VenueError, VenueMarginMode, VenueOrderType, VenuePlaceOrder,
};
use mochi_plugin_host::{
    CallError, HostError, PluginLink, PluginSource, PluginState, PluginVenue, Redact,
    RestartPolicy, Supervisor,
};
use mochi_plugin_protocol::manifest::Manifest;
use mochi_plugin_protocol::messages::Request;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::time::Instant;
use zeroize::Zeroizing;

const TIMEOUT: Duration = Duration::from_secs(10);

fn redact() -> Redact {
    Arc::new(|text: &str| text.replace("REDACTME", "[redacted]"))
}

fn fake_manifest(protocol: u32) -> Value {
    json!({
        "id": "fake",
        "name": "Fake",
        "version": "1.0.0",
        "protocol_version": protocol,
        "environments": ["demo", "live"],
        "credential_fields": [{ "name": "api_key", "label": "API key", "secret": true }],
        "capabilities": {
            "native_protection": { "stop_loss": true, "take_profit": true, "trailing": false },
            "key_permissions": true,
            "demo": true
        },
        "domains": ["fake.example"],
        "instrument_ids": { "quote_suffix": "USDT", "template": "{base}-USDT-SWAP", "keep_if_contains": "-" },
        "pages": { "recent_fills": 50, "execution_history": 60, "positions_history": 70 }
    })
}

/// What a fake plugin does with one request.
enum Act {
    Reply(Value, Value),
    /// A line the plugin writes unasked: an event.
    Line(Value),
    Exit,
}

fn answer(request: &Value, value: Value) -> Act {
    Act::Reply(request["id"].clone(), json!({ "ok": value }))
}

type Script = Box<dyn FnMut(&Value) -> Vec<Act> + Send>;

/// An in-process plugin that answers `hello` with [`fake_manifest`] and everything else with its
/// script; `make` builds a fresh script for each start.
fn fake(protocol: u32, make: impl Fn() -> Script + Send + Sync + 'static) -> PluginSource {
    PluginSource::InProcess(Arc::new(move |input, mut output| {
        let mut script = make();
        Box::pin(async move {
            let mut lines = BufReader::new(input).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let request: Value = serde_json::from_str(&line).unwrap();
                let acts = match request["method"] == "hello" {
                    true => vec![answer(&request, fake_manifest(protocol))],
                    false => script(&request),
                };
                for act in acts {
                    match act {
                        Act::Reply(id, outcome) => {
                            let line = json!({ "id": id, "outcome": outcome });
                            output
                                .write_all(format!("{line}\n").as_bytes())
                                .await
                                .unwrap();
                        }
                        Act::Line(line) => {
                            output
                                .write_all(
                                    format!(
                                        "{line}
"
                                    )
                                    .as_bytes(),
                                )
                                .await
                                .unwrap();
                        }
                        Act::Exit => return,
                    }
                }
            }
        })
    }))
}

fn silent() -> PluginSource {
    fake(1, || Box::new(|_| Vec::new()))
}

fn credentials() -> BTreeMap<String, Zeroizing<String>> {
    BTreeMap::from([("api_key".to_string(), Zeroizing::new("k-123".to_string()))])
}

async fn open_venue(source: PluginSource) -> (Arc<Supervisor>, PluginVenue) {
    open_venue_with(source, RestartPolicy::default()).await
}

async fn open_venue_with(
    source: PluginSource,
    policy: RestartPolicy,
) -> (Arc<Supervisor>, PluginVenue) {
    let supervisor = Arc::new(Supervisor::new(source, redact(), policy));
    let manifest: Manifest = serde_json::from_value(fake_manifest(1)).unwrap();
    let venue = PluginVenue::open(
        supervisor.clone(),
        manifest,
        Environment::Demo,
        credentials(),
    )
    .await
    .unwrap();
    (supervisor, venue)
}

fn test_plugin(scenario: &str) -> PluginSource {
    PluginSource::ProcessWithArgs {
        executable: env!("CARGO_BIN_EXE_mochi-test-plugin").into(),
        args: vec![scenario.to_string()],
    }
}

#[tokio::test]
async fn handshake_reads_manifest() {
    let (link, manifest) = PluginLink::connect(silent(), redact()).await.unwrap();
    assert_eq!(manifest.id, "fake");
    assert_eq!(manifest.name, "Fake");
    assert_eq!(manifest.pages.execution_history, 60);
    assert!(!link.is_stopped());
    assert_eq!(link.pid(), None);
}

#[tokio::test]
async fn replies_matched_by_id_out_of_order() {
    // Holds the first request until the second arrives, then answers the second first.
    let source = fake(1, || {
        let mut held: Option<Value> = None;
        Box::new(move |request| match held.take() {
            None => {
                held = Some(request.clone());
                Vec::new()
            }
            Some(first) => vec![
                answer(request, request["params"].clone()),
                answer(&first, first["params"].clone()),
            ],
        })
    });
    let (link, _) = PluginLink::connect(source, redact()).await.unwrap();
    let track = |symbol: &str| Request::Track {
        symbol: symbol.into(),
    };
    let (first, second) = tokio::join!(
        link.call(track("AAAUSDT"), TIMEOUT),
        link.call(track("BBBUSDT"), TIMEOUT)
    );
    assert_eq!(first.unwrap(), json!({ "symbol": "AAAUSDT" }));
    assert_eq!(second.unwrap(), json!({ "symbol": "BBBUSDT" }));
}

fn order() -> VenuePlaceOrder {
    VenuePlaceOrder {
        symbol: "BTCUSDT".into(),
        margin_mode: VenueMarginMode::Isolated,
        side: OrderSide::Buy,
        order_type: VenueOrderType::Market,
        size: "1".into(),
        client_order_id: "abc".into(),
        price: None,
        reduce_only: None,
        attached_algos: None,
    }
}

/// Opens session 1, then answers every venue call with `on_call`.
fn venue_plugin(on_call: fn(&Value) -> Vec<Act>) -> PluginSource {
    fake(1, move || {
        Box::new(move |request| match request["method"].as_str() {
            Some("open_session") => vec![answer(request, json!({ "session": 1 }))],
            Some("venue") => on_call(request),
            _ => Vec::new(),
        })
    })
}

#[tokio::test(start_paused = true)]
async fn timeout_is_unknown() {
    let (_supervisor, venue) = open_venue(venue_plugin(|_| Vec::new())).await;
    let began = Instant::now();
    assert_eq!(
        venue.place_order(order()).await,
        Err(VenueError::Unknown(
            "The Fake plugin did not answer in time".into()
        ))
    );
    assert_eq!(began.elapsed(), Duration::from_secs(30));
}

#[tokio::test(start_paused = true)]
async fn crash_mid_call_is_unknown() {
    let (_supervisor, venue) = open_venue(venue_plugin(|_| vec![Act::Exit])).await;
    assert_eq!(
        venue.place_order(order()).await,
        Err(VenueError::Unknown("The Fake plugin stopped".into()))
    );
}

#[tokio::test(start_paused = true)]
async fn unreadable_reply_is_unknown() {
    let (_supervisor, venue) = open_venue(venue_plugin(|request| {
        vec![Act::Reply(request["id"].clone(), json!({ "maybe": 1 }))]
    }))
    .await;
    let began = Instant::now();
    assert_eq!(
        venue.place_order(order()).await,
        Err(VenueError::Unknown(
            "The Fake plugin sent an answer that could not be read".into()
        ))
    );
    // Answered at once, not after the call's timeout.
    assert_eq!(began.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn undecodable_answer_is_unknown() {
    // A well-formed reply whose value is not the order id `place_order` returns.
    let (_supervisor, venue) =
        open_venue(venue_plugin(|request| vec![answer(request, json!(42))])).await;
    let began = Instant::now();
    assert_eq!(
        venue.place_order(order()).await,
        Err(VenueError::Unknown(
            "The Fake plugin sent an answer that could not be read".into()
        ))
    );
    assert_eq!(began.elapsed(), Duration::ZERO);
}

/// The first start opens sessions and dies on its first venue call; every later start dies
/// before it answers hello.
fn dies_after_first_call() -> PluginSource {
    let starts = Arc::new(AtomicUsize::new(0));
    let PluginSource::InProcess(first) = venue_plugin(|_| vec![Act::Exit]) else {
        unreachable!()
    };
    PluginSource::InProcess(Arc::new(move |input, output| {
        match starts.fetch_add(1, Ordering::SeqCst) {
            0 => first(input, output),
            _ => Box::pin(async {}),
        }
    }))
}

#[tokio::test(start_paused = true)]
async fn crashed_supervisor_is_invalid() {
    let policy = RestartPolicy {
        max_restarts: 1,
        window: Duration::from_secs(600),
        backoff: vec![Duration::from_secs(1)],
    };
    let (supervisor, venue) = open_venue_with(dies_after_first_call(), policy).await;
    assert_eq!(
        venue.place_order(order()).await,
        Err(VenueError::Unknown("The Fake plugin stopped".into()))
    );
    // One restart, which dies too: crashed, and nothing is sent.
    let not_running = Err(VenueError::Invalid("The Fake plugin is not running".into()));
    assert_eq!(venue.place_order(order()).await, not_running);
    assert!(matches!(supervisor.state(), PluginState::Crashed { .. }));
    assert_eq!(venue.place_order(order()).await, not_running);
}

#[tokio::test(start_paused = true)]
async fn slow_restart_is_invalid() {
    // The default policy's restarts wait 1 + 2 + 4 + 8 + 16 s, past the 30 s bound.
    let (supervisor, venue) =
        open_venue_with(dies_after_first_call(), RestartPolicy::default()).await;
    assert_eq!(
        venue.place_order(order()).await,
        Err(VenueError::Unknown("The Fake plugin stopped".into()))
    );
    let began = Instant::now();
    assert_eq!(
        venue.place_order(order()).await,
        Err(VenueError::Invalid("The Fake plugin is not running".into()))
    );
    assert_eq!(began.elapsed(), Duration::from_secs(30));
    // The abandoned start leaves the plugin stopped, not starting.
    assert_eq!(supervisor.state(), PluginState::Stopped);
}

#[tokio::test]
async fn crash_mid_call_is_stopped_for_a_real_process() {
    let (link, _) = PluginLink::connect(test_plugin("crash-on-call"), redact())
        .await
        .unwrap();
    let track = Request::Track {
        symbol: "BTCUSDT".into(),
    };
    assert_eq!(link.call(track, TIMEOUT).await, Err(CallError::Stopped));
    tokio::time::timeout(TIMEOUT, link.stopped()).await.unwrap();
    // Nothing more is answered once it stopped.
    assert_eq!(
        link.call(Request::FeedStart, TIMEOUT).await,
        Err(CallError::Stopped)
    );
}

#[tokio::test]
async fn wrong_protocol_refused() {
    let error = PluginLink::connect(fake(2, || Box::new(|_| Vec::new())), redact())
        .await
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "The Fake plugin speaks protocol 2; this MochiPrep needs 1"
    );
    // The supervisor does not retry a plugin that can never match.
    let supervisor = Supervisor::new(
        fake(2, || Box::new(|_| Vec::new())),
        redact(),
        RestartPolicy::default(),
    );
    assert!(matches!(
        supervisor.link().await,
        Err(HostError::Protocol { version: 2, .. })
    ));
    assert_eq!(
        supervisor.state(),
        PluginState::Crashed {
            text: "The Fake plugin speaks protocol 2; this MochiPrep needs 1".into()
        }
    );
}

/// Collects what the fmt subscriber writes.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;

    fn make_writer(&'a self) -> Captured {
        self.clone()
    }
}

#[tokio::test]
async fn stderr_masks_session_secrets() {
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let (link, _) = PluginLink::connect(test_plugin("echo"), redact())
        .await
        .unwrap();
    link.add_secret(Zeroizing::new("hunter2-secret".into()));
    let open = Request::OpenSession {
        environment: Environment::Demo,
        credentials: BTreeMap::from([
            ("api_key".to_string(), "hunter2-secret".to_string()),
            ("note".to_string(), "REDACTME".to_string()),
        ]),
    };
    link.call(open, TIMEOUT).await.unwrap();
    // A line over the cap, with the secret past the cap, is dropped whole.
    let long = Request::Track {
        symbol: "LONG".into(),
    };
    link.call(long, TIMEOUT).await.unwrap();

    let deadline = Instant::now() + TIMEOUT;
    while !(captured.text().contains("open_session") && captured.text().contains("dropped")) {
        assert!(
            Instant::now() < deadline,
            "no stderr line: {}",
            captured.text()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let logs = captured.text();
    assert!(logs.contains("plugin::test"), "{logs}");
    assert!(logs.contains(r#""api_key":"***""#), "{logs}");
    assert!(logs.contains("[redacted]"), "{logs}");
    assert!(!logs.contains("hunter2-secret"), "{logs}");
    assert!(!logs.contains("REDACTME"), "{logs}");
    assert!(
        logs.contains("(a log line over the length limit was dropped)"),
        "{logs}"
    );
    assert!(
        !logs.contains("xxxxxxxx"),
        "no piece of the long line is logged"
    );
}

#[tokio::test(start_paused = true)]
async fn restart_backoff_then_crashed() {
    let starts = Arc::new(AtomicUsize::new(0));
    let counter = starts.clone();
    // Dies at once, before it answers hello.
    let source = PluginSource::InProcess(Arc::new(move |_, _| {
        counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {})
    }));
    let supervisor = Supervisor::new(source, redact(), RestartPolicy::default());
    assert_eq!(supervisor.state(), PluginState::Stopped);

    let began = Instant::now();
    let error = supervisor.link().await.err().unwrap();
    // The first start and 5 restarts, after 1 + 2 + 4 + 8 + 16 s.
    assert_eq!(starts.load(Ordering::SeqCst), 6);
    assert_eq!(began.elapsed(), Duration::from_secs(31));
    let text = "The plugin kept stopping and was not restarted: \
                The plugin stopped during its handshake";
    assert_eq!(error, HostError::Crashed(text.into()));
    assert_eq!(
        supervisor.state(),
        PluginState::Crashed { text: text.into() }
    );

    // Crashed stays crashed: no more starts.
    assert!(supervisor.link().await.is_err());
    assert_eq!(starts.load(Ordering::SeqCst), 6);
    assert_eq!(*supervisor.on_restart().borrow(), 0);
}

#[derive(Default)]
struct Seen {
    opens: Vec<(usize, Value)>,
    calls: Vec<(usize, Value)>,
}

#[tokio::test(start_paused = true)]
async fn plugin_venue_reopens_session_after_restart() {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let starts = Arc::new(AtomicUsize::new(0));
    let source = fake(1, {
        let seen = seen.clone();
        move || {
            let instance = starts.fetch_add(1, Ordering::SeqCst) + 1;
            let seen = seen.clone();
            Box::new(move |request| {
                let params = &request["params"];
                match request["method"].as_str() {
                    Some("open_session") => {
                        let opened = (instance, params["credentials"].clone());
                        seen.lock().unwrap().opens.push(opened);
                        vec![answer(request, json!({ "session": instance * 10 }))]
                    }
                    // The first instance crashes on its first call.
                    Some("venue") if instance == 1 => vec![Act::Exit],
                    Some("venue") => {
                        let call = (instance, params["session"].clone());
                        seen.lock().unwrap().calls.push(call);
                        vec![answer(request, Value::Null)]
                    }
                    _ => Vec::new(),
                }
            })
        }
    });
    let (supervisor, venue) = open_venue(source).await;
    assert_eq!(*supervisor.on_restart().borrow(), 1);

    assert_eq!(
        venue.balance().await,
        Err(VenueError::Unknown("The Fake plugin stopped".into()))
    );
    assert_eq!(supervisor.state(), PluginState::Stopped);
    assert_eq!(venue.balance().await, Ok(None));

    assert_eq!(*supervisor.on_restart().borrow(), 2);
    assert_eq!(supervisor.state(), PluginState::Running);
    let seen = seen.lock().unwrap();
    let credentials = json!({ "api_key": "k-123" });
    assert_eq!(
        seen.opens,
        [(1, credentials.clone()), (2, credentials.clone())]
    );
    assert_eq!(seen.calls, [(2, json!(20))]);
    // The sync methods come from the manifest.
    assert_eq!(venue.name(), "Fake");
    assert_eq!(venue.instrument_id("BTCUSDT"), "BTC-USDT-SWAP");
    assert_eq!(venue.recent_fills_page(), 50);
    assert_eq!(venue.execution_history_page(), 60);
    assert_eq!(venue.positions_history_page(), 70);
    assert_eq!(
        venue.client_order_id("order-1"),
        mochi_exchange::ids::to_cl_ord_id("order-1")
    );
}

/// A session the plugin no longer has is opened again on the same plugin: the call that found it
/// gone fails as not done, and the next one runs on the new session.
#[tokio::test(start_paused = true)]
async fn plugin_venue_reopens_a_session_the_plugin_lost() {
    let opens = Arc::new(AtomicUsize::new(0));
    let source = fake(1, {
        let opens = opens.clone();
        move || {
            let opens = opens.clone();
            Box::new(move |request| match request["method"].as_str() {
                Some("open_session") => {
                    let session = opens.fetch_add(1, Ordering::SeqCst) + 1;
                    vec![answer(request, json!({ "session": session }))]
                }
                // Session 1 is gone on the plugin's side, as after its worker stopped.
                Some("venue") if request["params"]["session"] == 1 => vec![Act::Reply(
                    request["id"].clone(),
                    json!({ "err": { "kind": "no_session", "session": 1 } }),
                )],
                Some("venue") => vec![answer(request, Value::Null)],
                _ => Vec::new(),
            })
        }
    });
    let (supervisor, venue) = open_venue(source).await;
    assert_eq!(
        venue.balance().await,
        Err(VenueError::Invalid(
            "The Fake plugin had closed this account's session; try again".into()
        ))
    );
    assert_eq!(venue.balance().await, Ok(None));
    assert_eq!(opens.load(Ordering::SeqCst), 2);
    // The plugin was never restarted.
    assert_eq!(*supervisor.on_restart().borrow(), 1);
}

/// Every text a plugin writes into an error is masked before it becomes a `VenueError`, which is
/// saved with orders and shown in the browser: the session's credentials, then the redactor.
#[tokio::test(start_paused = true)]
async fn plugin_error_texts_are_masked() {
    let (_supervisor, venue) = open_venue(venue_plugin(|request| {
        let error = match request["params"]["call"]["call"].as_str() {
            Some("balance") => json!({ "kind": "unknown", "text": "lost k-123 REDACTME" }),
            Some("positions") => json!({ "kind": "invalid", "text": "bad k-123" }),
            _ => json!({
                "kind": "rejection",
                "code": "k-123",
                "message": "refused k-123",
                "display": "Fake: refused k-123 REDACTME",
            }),
        };
        vec![Act::Reply(request["id"].clone(), json!({ "err": error }))]
    }))
    .await;
    assert_eq!(
        venue.balance().await,
        Err(VenueError::Unknown("lost *** [redacted]".into()))
    );
    assert_eq!(
        venue.positions().await,
        Err(VenueError::Invalid("bad ***".into()))
    );
    assert_eq!(
        venue.place_order(order()).await,
        Err(VenueError::Rejection {
            code: "***".into(),
            message: "refused ***".into(),
            display: "Fake: refused *** [redacted]".into(),
            kind: None,
        })
    );
}

/// The plugin's refusal of a session is masked too.
#[tokio::test(start_paused = true)]
async fn open_session_refusal_is_masked() {
    let source = fake(1, || {
        Box::new(|request| match request["method"].as_str() {
            Some("open_session") => vec![Act::Reply(
                request["id"].clone(),
                json!({ "err": { "kind": "invalid", "text": "key k-123 REDACTME refused" } }),
            )],
            _ => Vec::new(),
        })
    });
    let supervisor = Arc::new(Supervisor::new(source, redact(), RestartPolicy::default()));
    let manifest: Manifest = serde_json::from_value(fake_manifest(1)).unwrap();
    let opened = PluginVenue::open(supervisor, manifest, Environment::Demo, credentials()).await;
    assert_eq!(
        opened.err(),
        Some(VenueError::Invalid("key *** [redacted] refused".into()))
    );
}

/// A plugin that closed its stdin is stopped at the first write that fails, so the supervisor
/// starts a new one instead of every call failing on the same link.
#[tokio::test]
async fn a_plugin_that_stops_reading_is_stopped() {
    let source = PluginSource::InProcess(Arc::new(|input, mut output| {
        Box::pin(async move {
            let mut lines = BufReader::new(input).lines();
            let line = lines.next_line().await.unwrap().unwrap();
            let hello: Value = serde_json::from_str(&line).unwrap();
            let reply = json!({ "id": hello["id"], "outcome": { "ok": fake_manifest(1) } });
            output
                .write_all(
                    format!(
                        "{reply}
"
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            // Stdin closed, stdout still open.
            drop(lines);
            std::future::pending::<()>().await;
        })
    }));
    let (link, _) = PluginLink::connect(source, redact()).await.unwrap();
    let track = Request::Track {
        symbol: "BTCUSDT".into(),
    };
    assert_eq!(link.call(track, TIMEOUT).await, Err(CallError::Stopped));
    assert!(link.is_stopped());
}

/// A call given up while it waits for another call's write has sent nothing, so the plugin
/// keeps running; only giving up part way through its own line stops it.
#[tokio::test]
async fn a_call_given_up_while_queued_leaves_the_plugin_running() {
    // Answers the handshake, then reads nothing more, so a long line fills the pipe.
    let source = PluginSource::InProcess(Arc::new(|input, mut output| {
        Box::pin(async move {
            let mut lines = BufReader::new(input).lines();
            let line = lines.next_line().await.unwrap().unwrap();
            let hello: Value = serde_json::from_str(&line).unwrap();
            let reply = json!({ "id": hello["id"], "outcome": { "ok": fake_manifest(1) } });
            output
                .write_all(
                    format!(
                        "{reply}
"
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let _keep = lines;
            std::future::pending::<()>().await;
        })
    }));
    let (link, _) = PluginLink::connect(source, redact()).await.unwrap();
    let track = |symbol: String| Request::Track { symbol };
    // Longer than the pipe holds: its write stays part way through, holding the writer.
    let mut long = Box::pin(link.call(track("A".repeat(1 << 20)), TIMEOUT));
    let mut queued = Box::pin(link.call(track("BTCUSDT".into()), TIMEOUT));
    for call in [long.as_mut(), queued.as_mut()] {
        tokio::select! {
            biased;
            _ = call => panic!("nothing can answer"),
            () = std::future::ready(()) => {}
        }
    }
    drop(queued);
    assert!(!link.is_stopped(), "the queued call had sent nothing");
    drop(long);
    assert!(link.is_stopped(), "a half-written line broke the stream");
}

fn running(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let output = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).contains("mochi-test-plugin")
    }
    #[cfg(not(windows))]
    {
        let output = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        let stat = String::from_utf8_lossy(&output.stdout);
        // A zombie has exited; only its parent has not reaped it yet.
        !stat.trim().is_empty() && !stat.trim().starts_with('Z')
    }
}

#[tokio::test]
async fn child_exits_when_link_dropped() {
    // `hang` keeps running after its stdin closes, so only the kill ends it.
    let (link, _) = PluginLink::connect(test_plugin("hang"), redact())
        .await
        .unwrap();
    let pid = link.pid().unwrap();
    assert!(running(pid));
    drop(link);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while running(pid) {
        assert!(
            std::time::Instant::now() < deadline,
            "the plugin is still running"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn child_env_is_cleared() {
    // Edition 2021: setting it is safe; no other test reads it.
    std::env::set_var("MOCHIPREP_HOST_TEST", "1");
    let (link, _) = PluginLink::connect(test_plugin("echo"), redact())
        .await
        .unwrap();
    let answer = link
        .call(Request::ListInstruments { fresh: false }, TIMEOUT)
        .await
        .unwrap();
    let keys: Vec<String> = serde_json::from_value(answer["env"].clone()).unwrap();
    assert!(
        keys.iter().all(|key| !key.starts_with("MOCHIPREP_")),
        "{keys:?}"
    );
    let allowed: &[&str] = if cfg!(windows) {
        &["PATH", "SYSTEMROOT", "TEMP", "TMP"]
    } else {
        &["PATH"]
    };
    assert!(
        keys.iter()
            .all(|key| allowed.contains(&key.to_uppercase().as_str())),
        "{keys:?}"
    );
    assert!(keys.iter().any(|key| key.eq_ignore_ascii_case("PATH")));
}

/// The test plugin's own `hello` manifest, as a package's static manifest.
fn test_plugin_manifest() -> String {
    json!({
        "id": "test", "name": "Test", "version": "0.0.0", "protocol_version": 1,
        "environments": ["demo"], "credential_fields": [],
        "capabilities": {
            "native_protection": { "stop_loss": false, "take_profit": false, "trailing": false },
            "key_permissions": false, "demo": true
        },
        "domains": [],
        "instrument_ids": { "quote_suffix": "USDT", "template": "{base}-USDT", "keep_if_contains": "-" },
        "pages": { "recent_fills": 10, "execution_history": 10, "positions_history": 10 }
    })
    .to_string()
}

/// An installed plugin's files are checked before it starts: the signed install starts, and
/// once its executable changes on disk the next start is refused and the state says why.
#[tokio::test]
async fn installed_source_is_checked_before_every_start() {
    use mochi_plugin_host::package::{Package, Trust, TARGET};
    use mochi_plugin_host::test_signer::{package_bytes, TestKey};
    use mochi_plugin_host::{InstalledTrust, Installer};

    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::generate();
    let exe = std::fs::read(env!("CARGO_BIN_EXE_mochi-test-plugin")).unwrap();
    let installer = Arc::new(Installer::new(dir.path()));
    let bytes = package_bytes(&key, &test_plugin_manifest(), &exe, TARGET);
    let trusted = key.public_key_text();
    let verified = installer
        .verify(&Package::parse(&bytes).unwrap(), Trust::Publisher(&trusted))
        .unwrap();
    let installed = installer.install(&verified, &bytes).unwrap();
    let source_with =
        |trust: InstalledTrust, version: &str, manifest: &Manifest| PluginSource::Installed {
            installer: installer.clone(),
            id: "test".into(),
            version: version.into(),
            trust,
            manifest: Box::new(manifest.clone()),
        };
    let manifest = installed.manifest.clone();
    let source = source_with(
        InstalledTrust::Publisher(trusted.clone()),
        "0.0.0",
        &manifest,
    );

    // Another version than the approved one, or another manifest than the core read, is refused.
    let other_version = source_with(
        InstalledTrust::Publisher(trusted.clone()),
        "0.0.1",
        &manifest,
    );
    let supervisor = Supervisor::new(other_version, redact(), RestartPolicy::default());
    assert_eq!(
        supervisor.link().await.err(),
        Some(HostError::Invalid(
            "The test plugin is not installed".into()
        ))
    );
    let mut renamed = manifest.clone();
    renamed.name = "Renamed".into();
    let changed_manifest = source_with(
        InstalledTrust::Publisher(trusted.clone()),
        "0.0.0",
        &renamed,
    );
    let supervisor = Supervisor::new(changed_manifest, redact(), RestartPolicy::default());
    assert_eq!(
        supervisor.link().await.err(),
        Some(HostError::Invalid(
            "The plugin's files changed since MochiPrep started".into()
        ))
    );

    // One supervisor throughout, so the check is seen to run again at a restart, not only at a
    // supervisor's first start.
    let policy = RestartPolicy {
        backoff: vec![Duration::ZERO],
        ..RestartPolicy::default()
    };
    let supervisor = Supervisor::new(source, redact(), policy);
    let link = supervisor.link().await.unwrap();
    assert!(link.pid().is_some());
    assert_eq!(supervisor.state(), PluginState::Running);
    link.stop().await;
    drop(link);

    // A running executable cannot be written on Windows, so wait for the killed child to go.
    let path = installed.dir.join(if cfg!(windows) {
        "plugin.exe"
    } else {
        "plugin"
    });
    let mut changed = exe.clone();
    changed.push(0);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::fs::write(&path, &changed).is_err() {
        assert!(
            std::time::Instant::now() < deadline,
            "the plugin is still running"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let text = "The plugin file does not match its signature".to_string();
    assert_eq!(
        supervisor.link().await.err(),
        Some(HostError::Invalid(text.clone()))
    );
    assert_eq!(
        supervisor.state(),
        PluginState::Invalid { text: text.clone() }
    );
    // It stays refused: the same files would fail the same check.
    assert_eq!(
        supervisor.link().await.err(),
        Some(HostError::Invalid(text))
    );

    // Trust comes from the caller's record, not the key saved beside the files.
    let other = TestKey::generate();
    let wrong = source_with(
        InstalledTrust::Publisher(other.public_key_text()),
        "0.0.0",
        &manifest,
    );
    let supervisor = Supervisor::new(wrong, redact(), RestartPolicy::default());
    assert!(matches!(
        supervisor.link().await,
        Err(HostError::Invalid(_))
    ));
}

/// An installed plugin is named by the manifest the core verified, not by its own `hello`; one
/// whose `hello` names another id than its signed manifest never starts.
#[tokio::test]
async fn an_installed_plugin_is_named_by_its_signed_manifest() {
    use mochi_plugin_host::package::{Package, Trust, TARGET};
    use mochi_plugin_host::test_signer::{package_bytes, TestKey};
    use mochi_plugin_host::{InstalledTrust, Installer};

    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::generate();
    let exe = std::fs::read(env!("CARGO_BIN_EXE_mochi-test-plugin")).unwrap();
    let installer = Arc::new(Installer::new(dir.path()));
    let trusted = key.public_key_text();
    // The test plugin's `hello` says id `test`, name `Test`.
    let install = |id: &str, name: &str| {
        let mut manifest: Value = serde_json::from_str(&test_plugin_manifest()).unwrap();
        manifest["id"] = json!(id);
        manifest["name"] = json!(name);
        let bytes = package_bytes(&key, &manifest.to_string(), &exe, TARGET);
        let verified = installer
            .verify(&Package::parse(&bytes).unwrap(), Trust::Publisher(&trusted))
            .unwrap();
        let installed = installer.install(&verified, &bytes).unwrap();
        PluginSource::Installed {
            installer: installer.clone(),
            id: id.into(),
            version: "0.0.0".into(),
            trust: InstalledTrust::Publisher(trusted.clone()),
            manifest: Box::new(installed.manifest),
        }
    };

    let (link, manifest) = PluginLink::connect(install("test", "Signed Test"), redact())
        .await
        .unwrap();
    assert_eq!(manifest.name, "Signed Test");
    drop(link);

    let error = PluginLink::connect(install("other", "Other"), redact())
        .await
        .err()
        .unwrap();
    assert_eq!(
        error,
        HostError::Invalid(
            "The Other plugin's handshake names another plugin than its signed manifest".into()
        )
    );
}

/// A plugin that dies at once while `broken` is set, else answers `hello` and then waits.
fn breakable(broken: Arc<std::sync::atomic::AtomicBool>, starts: Arc<AtomicUsize>) -> PluginSource {
    let PluginSource::InProcess(run) = silent() else {
        unreachable!("the fake runs in process")
    };
    PluginSource::InProcess(Arc::new(move |input, output| {
        starts.fetch_add(1, Ordering::SeqCst);
        if broken.load(Ordering::SeqCst) {
            Box::pin(async {})
        } else {
            run(input, output)
        }
    }))
}

#[tokio::test(start_paused = true)]
async fn retry_clears_crashed_and_starts_again() {
    let broken = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let starts = Arc::new(AtomicUsize::new(0));
    let supervisor = Supervisor::new(
        breakable(broken.clone(), starts.clone()),
        redact(),
        RestartPolicy::default(),
    );
    assert!(supervisor.link().await.is_err());
    assert!(matches!(supervisor.state(), PluginState::Crashed { .. }));
    assert_eq!(starts.load(Ordering::SeqCst), 6);

    // Fixed, and retried: the first start comes at once, with the restart history cleared.
    broken.store(false, Ordering::SeqCst);
    supervisor.retry().await;
    assert_eq!(supervisor.state(), PluginState::Stopped);
    let began = Instant::now();
    supervisor.link().await.unwrap();
    assert_eq!(began.elapsed(), Duration::ZERO);
    assert_eq!(supervisor.state(), PluginState::Running);
    assert_eq!(starts.load(Ordering::SeqCst), 7);

    // Retrying a running plugin leaves it running.
    supervisor.retry().await;
    assert_eq!(supervisor.state(), PluginState::Running);
    assert_eq!(starts.load(Ordering::SeqCst), 7);
}

#[tokio::test(start_paused = true)]
async fn shut_down_stops_the_plugin_for_good() {
    let broken = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let starts = Arc::new(AtomicUsize::new(0));
    let supervisor = Arc::new(Supervisor::new(
        breakable(broken.clone(), starts.clone()),
        redact(),
        RestartPolicy::default(),
    ));
    let link = supervisor.link().await.unwrap();
    supervisor.shut_down().await;
    assert!(link.is_stopped());
    let error = supervisor.link().await.err().unwrap();
    assert_eq!(
        error,
        HostError::Invalid("The plugin was stopped to be removed or replaced".into())
    );
    // A retry does not bring it back.
    supervisor.retry().await;
    assert!(supervisor.link().await.is_err());
    assert_eq!(starts.load(Ordering::SeqCst), 1);

    // A start waiting out its backoff gives up as soon as the plugin is shut down.
    broken.store(true, Ordering::SeqCst);
    let restarting = Arc::new(Supervisor::new(
        breakable(broken, starts.clone()),
        redact(),
        RestartPolicy::default(),
    ));
    let waiting = tokio::spawn({
        let restarting = restarting.clone();
        async move { restarting.link().await.err() }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let began = Instant::now();
    restarting.shut_down().await;
    assert!(began.elapsed() < Duration::from_secs(1));
    assert_eq!(
        waiting.await.unwrap(),
        Some(HostError::Invalid(
            "The plugin was stopped to be removed or replaced".into()
        ))
    );
}

/// An idle stop ends the process but not the plugin: the next use starts it again at once, with
/// no backoff, however often it was stopped. A crashed plugin is left crashed.
#[tokio::test(start_paused = true)]
async fn stop_lets_the_next_use_start_it_again() {
    let broken = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let starts = Arc::new(AtomicUsize::new(0));
    let supervisor = Supervisor::new(
        breakable(broken.clone(), starts.clone()),
        redact(),
        RestartPolicy::default(),
    );
    for round in 1..=8 {
        let link = supervisor.link().await.unwrap();
        assert_eq!(supervisor.state(), PluginState::Running);
        supervisor.stop().await;
        assert!(link.is_stopped());
        assert_eq!(supervisor.state(), PluginState::Stopped);
        let began = Instant::now();
        supervisor.link().await.unwrap();
        assert_eq!(began.elapsed(), Duration::ZERO, "round {round}");
        supervisor.stop().await;
    }
    assert_eq!(starts.load(Ordering::SeqCst), 16);

    broken.store(true, Ordering::SeqCst);
    assert!(supervisor.link().await.is_err());
    assert!(matches!(supervisor.state(), PluginState::Crashed { .. }));
    supervisor.stop().await;
    assert!(matches!(supervisor.state(), PluginState::Crashed { .. }));
}

/// A plugin that died on its own before an idle stop reached it crashed: the stop leaves it to
/// the next start, which waits out the restart backoff instead of starting at once.
#[tokio::test(start_paused = true)]
async fn stop_after_a_crash_keeps_the_restart_accounting() {
    // Answers hello, then exits.
    let source = PluginSource::InProcess(Arc::new(|input, mut output| {
        Box::pin(async move {
            let mut lines = BufReader::new(input).lines();
            if let Ok(Some(line)) = lines.next_line().await {
                let request: Value = serde_json::from_str(&line).unwrap();
                let line = json!({ "id": request["id"], "outcome": { "ok": fake_manifest(1) } });
                output
                    .write_all(
                        format!(
                            "{line}
"
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            }
        })
    }));
    let supervisor = Supervisor::new(source, redact(), RestartPolicy::default());
    let link = supervisor.link().await.unwrap();
    while !link.is_stopped() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    supervisor.stop().await;
    let began = Instant::now();
    supervisor.link().await.unwrap();
    assert_eq!(began.elapsed(), Duration::from_secs(1));
}

/// Answers `get_algo` with the call it was sent, as the algo's symbol text.
fn echo_get_algo(request: &Value) -> Vec<Act> {
    let call = request["params"]["call"].to_string();
    vec![answer(request, json!({ "symbol": { "text": call } }))]
}

async fn echoed_call(venue: &PluginVenue, attached: bool) -> Value {
    let reference = mochi_exchange::venue::AttachedRef {
        symbol: "BTCUSDT".into(),
        parent_client_order_id: "parent1".into(),
        leg: "sl".into(),
    };
    let algo = match attached {
        true => venue.get_attached_algo("leg1", reference).await,
        false => venue.get_algo("leg1").await,
    };
    let algo = algo.unwrap().unwrap();
    let Some(mochi_exchange::venue::VenueField::Text(call)) = algo.symbol else {
        panic!("no echo");
    };
    serde_json::from_str(&call).unwrap()
}

/// The engine reads the manifest's capabilities, and the `attached` hint reaches only a plugin
/// that declared it names attached legs itself.
#[tokio::test(start_paused = true)]
async fn plugin_venue_forwards_capabilities_and_the_attached_hint() {
    // A manifest from before the field: OKX's behaviour, and no hint ever sent.
    let (_supervisor, venue) = open_venue(venue_plugin(echo_get_algo)).await;
    let capabilities = venue.capabilities();
    assert!(capabilities.attached_algo_ids);
    assert!(!capabilities.native_protection.trailing);
    let sent = echoed_call(&venue, true).await;
    assert_eq!(sent["client_algo_id"], "leg1");
    assert!(sent.get("attached").is_none(), "{sent}");

    let mut manifest = fake_manifest(1);
    manifest["capabilities"]["attached_algo_ids"] = json!(false);
    let manifest: Manifest = serde_json::from_value(manifest).unwrap();
    let supervisor = Arc::new(Supervisor::new(
        venue_plugin(echo_get_algo),
        redact(),
        RestartPolicy::default(),
    ));
    let venue = PluginVenue::open(supervisor, manifest, Environment::Demo, credentials())
        .await
        .unwrap();
    assert!(!venue.capabilities().attached_algo_ids);
    let sent = echoed_call(&venue, true).await;
    assert_eq!(
        sent["attached"],
        json!({ "symbol": "BTCUSDT", "parent_client_order_id": "parent1", "leg": "sl" })
    );
    // A plain lookup still carries no hint.
    let sent = echoed_call(&venue, false).await;
    assert!(sent.get("attached").is_none(), "{sent}");
}

/// `account_update` wakes the venue only for its own session.
#[tokio::test]
async fn account_updates_wake_only_their_own_session() {
    let source = fake(1, || {
        let mut calls = 0;
        Box::new(move |request| match request["method"].as_str() {
            Some("open_session") => vec![answer(request, json!({ "session": 7 }))],
            Some("venue") => {
                calls += 1;
                // Another session's update first, this session's only on the second call.
                let session = if calls == 1 { 99 } else { 7 };
                vec![
                    Act::Line(json!({ "event": "account_update", "session": session })),
                    answer(request, Value::Null),
                ]
            }
            _ => Vec::new(),
        })
    });
    let (_supervisor, venue) = open_venue(source).await;
    let venue = Arc::new(venue);
    let waiting = tokio::spawn({
        let venue = venue.clone();
        async move { venue.account_update().await }
    });
    // Let it subscribe before the plugin speaks.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!waiting.is_finished());
    assert_eq!(venue.balance().await, Ok(None));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !waiting.is_finished(),
        "another session's update must not wake it"
    );
    assert_eq!(venue.balance().await, Ok(None));
    tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("woken by its session's update")
        .unwrap();
}

/// Giving up a start during its handshake, then shutting down, still waits for the process:
/// Windows cannot delete a program that is running.
#[tokio::test]
async fn shut_down_waits_for_a_start_given_up() {
    let dir = tempfile::tempdir().unwrap();
    for round in 0..8 {
        let executable = dir.path().join(format!("plugin-{round}.exe"));
        std::fs::copy(env!("CARGO_BIN_EXE_mochi-test-plugin"), &executable).unwrap();
        let source = PluginSource::ProcessWithArgs {
            executable: executable.clone(),
            args: vec!["hang-hello".into()],
        };
        let supervisor = Supervisor::new(source, redact(), RestartPolicy::default());
        let start = tokio::time::timeout(Duration::from_millis(300), supervisor.link());
        assert!(start.await.is_err());
        supervisor.shut_down().await;
        std::fs::remove_file(&executable).unwrap();
    }
}

/// A start can be given up while it waits for a plugin that failed its handshake to exit. The
/// process is left for the next stop to wait for.
#[tokio::test]
async fn shut_down_waits_for_a_failed_start_given_up_while_it_ends() {
    let dir = tempfile::tempdir().unwrap();
    let mut given_up = 0;
    for round in 0..8 {
        let executable = dir.path().join(format!("plugin-{round}.exe"));
        std::fs::copy(env!("CARGO_BIN_EXE_mochi-test-plugin"), &executable).unwrap();
        let source = PluginSource::ProcessWithArgs {
            executable: executable.clone(),
            args: vec!["bad-hello".into()],
        };
        let supervisor = Supervisor::new(source, redact(), RestartPolicy::default());
        let mut start = Box::pin(supervisor.link());
        let waiting = std::future::poll_fn(|cx| match start.as_mut().poll(cx) {
            Poll::Ready(_) => Poll::Ready(false),
            Poll::Pending if supervisor.awaits_failed_start() => Poll::Ready(true),
            Poll::Pending => Poll::Pending,
        });
        let waiting = tokio::time::timeout(Duration::from_secs(10), waiting).await;
        // A process that is gone at once leaves nothing to wait for.
        given_up += usize::from(waiting == Ok(true));
        drop(start);
        supervisor.shut_down().await;
        std::fs::remove_file(&executable).unwrap_or_else(|error| panic!("round {round}: {error}"));
    }
    assert!(
        given_up > 0,
        "no start was given up while its process ended"
    );
}
