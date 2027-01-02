//! What people ask through a chat plugin, from the line it sends to the answer it gets. The plugin
//! runs in this process, the accounts are paper ones on live prices or on the fake OKX.

use std::sync::atomic::AtomicUsize;

use mochi_ai::{
    AiProvider, AiRequest, CompletionFuture, ProviderError, ProviderErrorCode, ProviderKind,
};
use mochi_core::paper::CreateAccountArgs;
use mochi_decimal::Dec;
use mochi_domain::{Candle, DataSource, FeedStatus, OrderRequest, Quote, Timeframe};
use mochi_exchange_okx::mochi_okx::fake::{FakeOkx, API_KEY, PASSPHRASE, SECRET_KEY};
use mochi_plugin_protocol::integration::{Answer, Choice, Origin};
use mochi_server::operation_log::OperationLog;
use mochi_server::runtime::live_feed::FeedResult;
use mochi_server::runtime::{ClosePosition, LiveFeed, Runtime};
use mochi_server::validate::{self, Schema};
use mochi_store::rows;

use super::exchange_harness::{add_agent, arm_now, cycle, decision, wall_clock, Model, OkxFeed};
use super::*;

const ALL: &[&str] = &[
    "notify",
    "read",
    "act",
    "act_confirmed",
    "instruct",
    "settings",
];

/// The model the agents ask. While `held`, its answers wait for `release`; while `broken`, it has
/// none.
struct HeldModel {
    model: Model,
    held: AtomicBool,
    broken: AtomicBool,
    release: Notify,
}

impl AiProvider for HeldModel {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Openai
    }
    fn complete<'a>(&'a self, request: &'a AiRequest) -> CompletionFuture<'a> {
        Box::pin(async move {
            let answer = self.model.complete(request).await;
            if self.held.load(Ordering::SeqCst) {
                self.release.notified().await;
            }
            if self.broken.load(Ordering::SeqCst) {
                return Err(ProviderError::new(ProviderErrorCode::Auth, "refused"));
            }
            answer
        })
    }
}

struct Chat {
    w: World,
    /// The paper account `Main`, on live prices.
    main: String,
    model: Arc<HeldModel>,
    okx: Arc<FakeOkx>,
    log: Arc<OperationLog>,
    sent: AtomicUsize,
}

/// A card's texts, one per line.
fn said(card: &Card) -> String {
    let mut lines = vec![card.title.clone()];
    for field in &card.fields {
        lines.push(format!("{}: {}", field.name, field.value));
    }
    lines.extend(card.note.clone());
    lines.join("\n")
}

fn button(card: &Card, kind: &str) -> String {
    let button = card.buttons.iter().find(|b| b.value.starts_with(kind));
    button
        .unwrap_or_else(|| panic!("no {kind}: {card:?}"))
        .value
        .clone()
}

impl Chat {
    /// A running plugin that was granted `scopes`, its user 42 and group -100, and account `Main`.
    async fn new(scopes: &[&str]) -> Chat {
        Chat::with(scopes, |_| {}).await
    }

    async fn with(scopes: &[&str], tweak: impl FnOnce(&mut RuntimeOptions)) -> Chat {
        let dir = tempfile::tempdir().unwrap();
        let official = TestKey::generate();
        let plugin = Arc::new(Fake::default());
        let model = Arc::new(HeldModel {
            model: Model::answering(decision("BTCUSDT", "HOLD", None, None).to_string()),
            held: AtomicBool::new(false),
            broken: AtomicBool::new(false),
            release: Notify::new(),
        });
        let okx = FakeOkx::new();
        let log = Arc::new(OperationLog::open(&dir.path().join("logs"), -1).unwrap());
        let mut options = options(&dir, &official, &plugin);
        options.live = Arc::new(OkxFeed);
        options.operation_logs = Some(log.clone());
        let asked = model.clone();
        options.provider_factory = Some(Arc::new(move |_, _| Ok(asked.clone())));
        okx_plugin::install_trading(&mut options, &okx);
        tweak(&mut options);
        let runtime = RuntimeHandle::start(options).unwrap();
        let w = World {
            state: AppState::new(Arc::new(config()), runtime),
            official,
            dir,
            plugin,
        };
        let key = TestKey::generate();
        w.install(&key, sign(&key, &manifest("1.0.0", scopes)))
            .await;
        let access = json!({
            "users": [{ "id": "42", "label": "Me", "ping": false }],
            "chats": [{ "id": "-100", "label": "Group" }]
        });
        w.ok("PUT", "/api/integrations/acme/access", Some(access))
            .await;
        w.ok("PUT", CONFIG, Some(values())).await;
        w.state_is("running").await;
        until("configured", async || w.plugin.count("configure") > 0).await;
        let main = new_account(&w, "Main").await;
        Chat {
            w,
            main,
            model,
            okx,
            log,
            sent: AtomicUsize::new(0),
        }
    }

    fn rt(&self) -> &RuntimeHandle {
        &self.w.state.runtime
    }

    fn origin(&self) -> Origin {
        Origin {
            interaction: format!("i-{}", self.sent.fetch_add(1, Ordering::SeqCst)),
            user: "42".into(),
            chat: "42".into(),
            private: true,
            sent_at_ms: wall_clock(),
        }
    }

    fn send(&self, origin: &Origin, line: &str) {
        let (name, args) = line.split_once(' ').unwrap_or((line, ""));
        let events = self.w.plugin.status.lock().unwrap().clone().unwrap();
        events.command(origin.clone(), name.into(), args.into());
    }

    async fn answer_to(&self, origin: &Origin) -> Answer {
        let mut found = None;
        until(&format!("{} answered", origin.interaction), async || {
            let answers = self.w.plugin.answers.lock().unwrap();
            let answer = answers.iter().find(|(id, _)| *id == origin.interaction);
            found = answer.map(|(_, answer)| answer.clone());
            found.is_some()
        })
        .await;
        found.unwrap()
    }

    async fn card_for(&self, origin: &Origin) -> Card {
        match self.answer_to(origin).await {
            Answer::Card { card, .. } => card,
            other => panic!("{other:?}"),
        }
    }

    /// The card user 42 gets for `line`, in private.
    async fn ask(&self, line: &str) -> Card {
        let origin = self.origin();
        self.send(&origin, line);
        self.card_for(&origin).await
    }

    async fn press(&self, value: &str) -> Card {
        let origin = self.origin();
        let events = self.w.plugin.status.lock().unwrap().clone().unwrap();
        events.press(origin.clone(), value.into());
        self.card_for(&origin).await
    }

    /// Asks `line`, then confirms it.
    async fn confirmed(&self, line: &str) -> Card {
        let question = self.ask(line).await;
        self.press(&button(&question, "confirm:")).await
    }

    async fn place(&self, account: &str, side: &str, quantity: &str) {
        let request: OrderRequest = serde_json::from_value(json!({
            "accountId": account, "clientOrderId": uuid::Uuid::new_v4().to_string(),
            "symbol": "BTCUSDT", "side": side, "type": "MARKET", "quantity": quantity,
            "leverage": 3, "stopLoss": if side == "BUY" { "60000" } else { "80000" },
        }))
        .unwrap();
        let engine = self.rt().execution(account).await.unwrap();
        let placed = engine.place_order(request).await.unwrap();
        assert!(!placed.fills.is_empty(), "{placed:?}");
    }

    async fn positions(&self, account: &str) -> Vec<Value> {
        let path = format!("/api/accounts/{account}/positions");
        let views = self.w.ok("GET", &path, None).await;
        views.as_array().unwrap().clone()
    }

    /// An exchange account on the fake OKX.
    async fn connect(&self, environment: &str) -> String {
        let input = validate::parse_body(
            Schema::OkxConnect,
            &json!({
                "apiKey": API_KEY, "secretKey": SECRET_KEY, "passphrase": PASSPHRASE,
                "name": "OKX", "environment": environment, "remember": false,
            }),
        )
        .unwrap();
        self.rt().connect_okx(input, None).await.unwrap().id
    }

    async fn arm(&self, account: &str) {
        let id = account.to_string();
        let armed = self.rt().call(move |r| arm_now(r, &id)).await;
        armed.unwrap().unwrap();
    }

    /// Holds the runtime up, so what is asked has to wait, until the sender is used; then does
    /// `work` before anything that waits. Needs a test with more than one thread.
    async fn busy_until<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Runtime) -> T + Send + 'static,
    ) -> (std::sync::mpsc::Sender<()>, tokio::task::JoinHandle<()>) {
        let (begun, at_it) = tokio::sync::oneshot::channel();
        let (resume, resumed) = std::sync::mpsc::channel();
        let rt = self.rt().clone();
        let at_work = tokio::spawn(async move {
            let done = rt.call(move |r| {
                begun.send(()).unwrap();
                let _ = resumed.recv();
                work(r);
            });
            done.await.unwrap();
        });
        at_it.await.unwrap();
        (resume, at_work)
    }

    async fn agent(&self) -> rows::Agent {
        let agent = self.rt().call(|r| r.require_agent("agent").unwrap());
        agent.await.unwrap()
    }

    /// Everything logged about chat commands.
    async fn logged(&self) -> String {
        self.log.flush().await;
        let mut text = String::new();
        let mut folders = vec![self.w.dir.path().join("logs")];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else if path.file_name().is_some_and(|name| name == "latest.log") {
                    text.push_str(&std::fs::read_to_string(path).unwrap());
                }
            }
        }
        text
    }

    async fn end(self) {
        self.w.shutdown().await;
    }
}

async fn new_account(w: &World, name: &str) -> String {
    let name = name.to_string();
    let made = w.state.runtime.call(move |r| {
        let args = CreateAccountArgs {
            name,
            source: DataSource::Live,
            market_exchange: None,
            initial_balance: None,
            is_demo: None,
            config: None,
        };
        r.engine_mut().create_account(args).unwrap().id
    });
    made.await.unwrap()
}

// ---- carrying -----------------------------------------------------------------------------------

#[tokio::test]
async fn a_command_is_answered_where_it_was_given() {
    let c = Chat::new(ALL).await;
    let group = Origin {
        chat: "-100".into(),
        private: false,
        ..c.origin()
    };
    c.send(&group, "status");
    assert_eq!(c.card_for(&group).await.title, "Status");
    c.end().await;
}

#[tokio::test]
async fn a_stranger_is_denied_without_a_word() {
    let c = Chat::new(ALL).await;
    let stranger = Origin {
        user: "7".into(),
        chat: "-100".into(),
        private: false,
        ..c.origin()
    };
    c.send(&stranger, "stop_all hunter2");
    assert_eq!(c.answer_to(&stranger).await, Answer::Denied);
    let log = c.logged().await;
    assert!(
        log.contains("1 commands from people not on the list"),
        "{log}"
    );
    assert!(!log.contains("hunter2"), "{log}");
    c.end().await;
}

/// A notification the plugin never takes, and an answer it never takes, hold up nothing else.
#[tokio::test]
async fn a_slow_command_delays_nothing_else() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "SIGNAL").await;
    c.model.held.store(true, Ordering::SeqCst);
    let slow = c.origin();
    c.send(&slow, "tell agent hello");
    until("the model is asked", async || {
        !c.model.model.prompts().is_empty()
    })
    .await;
    assert_eq!(c.ask("status").await.title, "Status");
    c.model.held.store(false, Ordering::SeqCst);
    c.model.release.notify_waiters();
    assert_eq!(c.card_for(&slow).await.title, "agent answered");

    c.w.reachable_places().await;
    assert_eq!(c.w.route(json!({ "acme/room": "on" })).await.0, 200);
    c.w.plugin.hung.store(true, Ordering::SeqCst);
    c.w.agent_paused().await;
    until("the card arrives", async || {
        !c.w.plugin.cards.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(c.ask("status").await.title, "Status");
    c.end().await;
}

#[tokio::test]
async fn more_than_eight_at_once_wait_but_stopping_does_not() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "AUTO").await;
    // Each keeps its place until the plugin took the answer.
    c.w.plugin.slow_answers.store(true, Ordering::SeqCst);
    for _ in 0..8 {
        c.ask("status").await;
    }
    let ninth = c.ask("status").await;
    assert!(ninth.title.starts_with("Too many commands"), "{ninth:?}");
    assert_eq!(c.ask("stop_all").await.title, "Everything is stopped");
    c.ask("mode agent signal").await;
    assert_eq!(c.agent().await.execution_mode, "SIGNAL");
    c.end().await;
}

/// Answers the plugin is slow to take, to people who are not even on the list, hold up nothing
/// that stops trading.
#[tokio::test(flavor = "multi_thread")]
async fn stopping_works_while_the_plugin_takes_no_answers() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "AUTO").await;
    c.w.plugin.slow_answers.store(true, Ordering::SeqCst);
    for _ in 0..70 {
        let stranger = Origin {
            user: "7".into(),
            ..c.origin()
        };
        c.send(&stranger, "status");
    }
    until("it has as many as it may", async || {
        c.w.plugin.answers.lock().unwrap().len() >= 64
    })
    .await;
    // Nor do they get more than that by asking for what is never held up.
    let before = c.w.plugin.answers.lock().unwrap().len();
    // They all come while the runtime is at something else, so none is looked at yet.
    let (resume, at_work) = c.busy_until(|_| {}).await;
    for _ in 0..600 {
        let stranger = Origin {
            user: "7".into(),
            ..c.origin()
        };
        c.send(&stranger, "stop_all");
    }
    let stop = c.origin();
    c.send(&stop, "stop_all");
    // Long enough for them to get as far as the runtime.
    tokio::time::sleep(Duration::from_millis(500)).await;
    resume.send(()).unwrap();
    at_work.await.unwrap();
    assert_eq!(c.card_for(&stop).await.title, "Everything is stopped");
    assert_eq!(c.w.plugin.answers.lock().unwrap().len(), before + 1);
    c.ask("mode agent signal").await;
    assert_eq!(c.agent().await.execution_mode, "SIGNAL");
    c.w.plugin.slow_answers.store(false, Ordering::SeqCst);
    c.w.plugin.release.notify_waiters();
    until("the others are answered too", async || {
        c.w.plugin.answers.lock().unwrap().len() == 72
    })
    .await;
    c.end().await;
}

/// The owner can press the same button again.
#[tokio::test]
async fn a_confirmation_outlives_a_busy_moment() {
    let c = Chat::new(ALL).await;
    c.place(&c.main, "BUY", "0.01").await;
    let question = c.ask("close main btc").await;
    let confirm = button(&question, "confirm:");
    c.w.plugin.slow_answers.store(true, Ordering::SeqCst);
    for _ in 0..8 {
        c.ask("status").await;
    }
    let busy = c.press(&confirm).await;
    assert!(busy.title.starts_with("Too many commands"), "{busy:?}");
    assert_eq!(c.positions(&c.main).await.len(), 1);
    c.w.plugin.slow_answers.store(false, Ordering::SeqCst);
    c.w.plugin.release.notify_waiters();
    let mut card = busy;
    until("there is a place", async || {
        card = c.press(&confirm).await;
        !card.title.starts_with("Too many commands")
    })
    .await;
    assert_eq!(card.title, "Position closed");
    c.end().await;
}

#[tokio::test]
async fn an_answer_is_not_given_to_the_next_start() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "SIGNAL").await;
    c.model.held.store(true, Ordering::SeqCst);
    c.send(&c.origin(), "tell agent hello");
    until("the model is asked", async || {
        !c.model.model.prompts().is_empty()
    })
    .await;
    c.w.plugin.crash.notify_one();
    until("it runs again", async || c.w.plugin.count("configure") == 2).await;
    c.model.held.store(false, Ordering::SeqCst);
    c.model.release.notify_waiters();
    // Logged as done, so it was worked out; and the next answer is the only one.
    until("the cycle is logged", async || {
        c.logged().await.contains("tell (11 characters) -> HOLD")
    })
    .await;
    c.ask("status").await;
    assert_eq!(c.w.plugin.answers.lock().unwrap().len(), 1);
    c.end().await;
}

#[tokio::test]
async fn a_plugin_that_stops_answering_is_restarted() {
    let quick = |options: &mut RuntimeOptions| {
        options.integration_timeout = Some(Duration::from_millis(300));
    };
    let c = Chat::with(ALL, quick).await;
    c.w.plugin.slow_answers.store(true, Ordering::SeqCst);
    for _ in 0..2 {
        c.ask("status").await;
    }
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(c.w.plugin.count("configure"), 1);
    c.ask("status").await;
    until("it is started again", async || {
        c.w.plugin.count("configure") == 2
    })
    .await;
    c.end().await;
}

#[tokio::test]
async fn what_is_over_a_limit_is_dropped() {
    let c = Chat::new(ALL).await;
    let long = Origin {
        interaction: "x".repeat(129),
        ..c.origin()
    };
    c.send(&long, "status");
    let spaced = Origin {
        user: "4 2".into(),
        ..c.origin()
    };
    c.send(&spaced, "status");
    c.send(&c.origin(), &format!("tell {}", "x".repeat(5000)));
    c.ask("status").await;
    assert_eq!(c.w.plugin.answers.lock().unwrap().len(), 1);
    c.end().await;
}

// ---- who and what -------------------------------------------------------------------------------

#[tokio::test]
async fn a_command_outside_the_granted_scopes_is_refused() {
    let c = Chat::new(&["notify", "read"]).await;
    for line in [
        "stop_all",
        "start x",
        "close a b",
        "tell a b",
        "mode a auto",
    ] {
        let card = c.ask(line).await;
        assert_eq!(card.title, "This plugin may not do that", "{line}");
    }
    for value in ["execute:dec_1", "dismiss:dec_1"] {
        let card = c.press(value).await;
        assert_eq!(card.title, "This plugin may not do that", "{value}");
    }
    let help = said(&c.ask("help").await);
    assert!(help.contains("status"), "{help}");
    assert!(!help.contains("stop_all"), "{help}");
    c.end().await;
}

#[tokio::test]
async fn an_unknown_command_lists_the_known_ones() {
    let c = Chat::new(ALL).await;
    let card = c.ask("arm Main").await;
    assert_eq!(card.title, "There is no such command");
    let text = said(&card);
    assert!(
        text.contains("close <account> <symbol> [long|short]"),
        "{text}"
    );
    assert!(!text.contains("\narm "), "{text}");
    // What Telegram sends when someone opens the chat.
    assert_eq!(c.ask("start").await.title, "Commands");
    c.end().await;
}

#[tokio::test]
async fn an_old_or_repeated_command_does_not_run() {
    let c = Chat::new(ALL).await;
    let old = Origin {
        sent_at_ms: wall_clock() - 130_000,
        ..c.origin()
    };
    c.send(&old, "stop_all");
    let card = c.card_for(&old).await;
    assert!(card.title.contains("too long ago"), "{card:?}");
    let once = c.origin();
    c.send(&once, "stop_all");
    c.card_for(&once).await;
    c.send(&once, "stop_all");
    c.ask("status").await;
    let stopped = c.logged().await.matches(": stop_all -> done").count();
    assert_eq!(stopped, 1);
    c.end().await;
}

// ---- looking ------------------------------------------------------------------------------------

#[tokio::test]
async fn status_shows_each_account() {
    let c = Chat::new(ALL).await;
    c.place(&c.main, "BUY", "0.01").await;
    let account = c.connect("OKX_LIVE").await;
    let text = said(&c.ask("status").await);
    assert!(text.contains("Main (Paper): Equity: 9,999."), "{text}");
    assert!(text.contains("Today (UTC): -"), "{text}");
    assert!(text.contains("OKX (Live)"), "{text}");
    assert!(text.contains("Not armed"), "{text}");
    c.arm(&account).await;
    let text = said(&c.ask("status").await);
    assert!(text.contains("\nArmed"), "{text}");
    let path = format!("/api/exchange/okx/{account}/disconnect");
    c.w.ok("POST", &path, Some(json!({}))).await;
    let text = said(&c.ask("status").await);
    assert!(text.contains("OKX (Live): Not connected"), "{text}");
    assert!(text.contains("Main (Paper): Equity"), "{text}");
    c.end().await;
}

#[tokio::test]
async fn positions_can_be_limited_to_one_account() {
    let c = Chat::new(ALL).await;
    let other = new_account(&c.w, "Other one").await;
    assert_eq!(
        said(&c.ask("positions").await),
        "Positions\nNo open positions"
    );
    c.place(&c.main, "BUY", "0.01").await;
    c.place(&other, "SELL", "0.02").await;
    let both = said(&c.ask("positions").await);
    assert!(
        both.contains("LONG BTCUSDT · Main (Paper): Size: 0.01 · 3x"),
        "{both}"
    );
    assert!(both.contains("SHORT BTCUSDT · Other one (Paper)"), "{both}");
    let one = said(&c.ask("positions other ONE").await);
    assert!(!one.contains("Main"), "{one}");
    assert!(one.contains("Size: 0.02"), "{one}");
    c.end().await;
}

#[tokio::test]
async fn an_agents_card_matches_the_arena() {
    let c = Chat::new(ALL).await;
    assert!(said(&c.ask("agents").await).contains("There are no agents yet"));
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "SIGNAL").await;
    c.place(&c.main, "BUY", "0.01").await;
    cycle(c.rt()).await;
    let list = said(&c.ask("agents").await);
    assert!(
        list.contains("agent: BTCUSDT · SIGNAL\nMain (Paper)\nIDLE"),
        "{list}"
    );
    let text = said(&c.ask("agent AGENT").await);
    let row = c.w.ok("GET", "/api/arena", None).await[0].clone();
    let pnl = Dec::parse(row["pnl"].as_str().unwrap()).unwrap();
    assert!(pnl.is_negative(), "{row}");
    let pnl = pnl.to_fixed_dp(2);
    assert!(text.contains(&format!("Result: {pnl}")), "{text}");
    assert!(text.contains("Trades: 0"), "{text}");
    assert!(text.contains("BTCUSDT HOLD"), "{text}");
    c.end().await;
}

/// An empty field would make Discord refuse the whole answer.
#[tokio::test]
async fn an_agent_that_chooses_its_pairs_is_shown_as_auto() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "SIGNAL").await;
    for (pairs, shown) in [
        (vec![], "AUTO"),
        (vec!["BTCUSDT", "ETHUSDT"], "AUTO: BTCUSDT, ETHUSDT"),
    ] {
        c.rt()
            .call(move |r| {
                let mut agent = r.require_agent("agent").unwrap();
                agent.auto_pairs =
                    serde_json::from_value(json!({"maxPairs": 3, "scanHours": 4, "exclude": []}))
                        .unwrap();
                agent.set_pairs(pairs.into_iter().map(str::to_string).collect());
                rows::save_agent(r.connection(), &agent).unwrap();
            })
            .await
            .unwrap();
        let list = said(&c.ask("agents").await);
        assert!(list.contains(&format!("agent: {shown} · SIGNAL")), "{list}");
        for command in ["agent agent", "start agent", "mode agent auto"] {
            let card = c.ask(command).await;
            let text = said(&card);
            assert!(text.contains(&format!(": {shown}\n")), "{command}: {text}");
            assert!(card.fields.iter().all(|f| !f.value.is_empty()), "{card:?}");
        }
    }
    c.end().await;
}

#[tokio::test]
async fn answers_use_the_saved_language_and_terms() {
    let c = Chat::new(ALL).await;
    c.place(&c.main, "BUY", "0.01").await;
    let wording = json!({
        "locale": "zh-Hant", "long": "做多", "short": "做空", "openLong": "買入開多",
        "openShort": "賣出開空", "closeLong": "賣出平多", "closeShort": "買入平空",
        "rise": "#ff0000", "fall": "#00ff00"
    });
    let wording = serde_json::from_value(wording).unwrap();
    c.rt()
        .call(move |r| r.set_notify_wording(wording, false))
        .await
        .unwrap()
        .unwrap();
    let text = said(&c.ask("positions").await);
    assert!(text.contains("做多 BTCUSDT · Main (模擬)"), "{text}");
    c.end().await;
}

#[tokio::test]
async fn a_secret_is_removed_from_answers_and_the_log() {
    let c = Chat::new(ALL).await;
    new_account(&c.w, SECRET).await;
    let text = said(&c.ask("status").await);
    assert!(!text.contains(SECRET), "{text}");
    c.ask(&format!("positions {SECRET}")).await;
    assert!(!c.logged().await.contains(SECRET));
    c.end().await;
}

// ---- lowering risk ------------------------------------------------------------------------------

#[tokio::test]
async fn stop_all_and_disarm_do_what_their_buttons_do() {
    let c = Chat::new(ALL).await;
    let account = c.connect("OKX_LIVE").await;
    c.arm(&account).await;
    add_agent(c.rt(), &account, &["BTCUSDT"], "AUTO").await;
    c.rt()
        .call(|r| r.start_agent("agent"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(c.ask("disarm okx").await.title, "OKX is disarmed");
    let agent = c.agent().await;
    assert_eq!(agent.status, "PAUSED");
    assert!(
        agent.status_detail.unwrap().contains("is not armed"),
        "why it paused"
    );

    c.arm(&account).await;
    c.rt()
        .call(|r| r.start_agent("agent"))
        .await
        .unwrap()
        .unwrap();
    let card = c.ask("stop_all").await;
    assert_eq!(said(&card), "Everything is stopped\nAgents stopped: 1");
    assert_eq!(c.agent().await.status, "IDLE");
    let status = c.w.ok("GET", "/api/exchange/status", None).await;
    assert!(!status.to_string().contains("\"armed\":true"), "{status}");
    c.end().await;
}

#[tokio::test]
async fn pause_dismiss_and_signal_mode_run_at_once() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "SIGNAL").await;
    let long = decision("BTCUSDT", "LONG", Some(69_000.), None).to_string();
    c.model.model.answer(long);
    let signal = cycle(c.rt()).await["id"].as_str().unwrap().to_string();
    let listed = said(&c.ask("signals").await);
    let short = &signal["dec_".len()..][..8];
    assert!(
        listed.contains(&format!("{short} · LONG BTCUSDT")),
        "{listed}"
    );
    let card = c.ask(&format!("dismiss {short}")).await;
    assert_eq!(card.title, "Suggestion dismissed");
    let card = c.ask(&format!("dismiss {signal}")).await;
    assert!(card.title.starts_with("No suggestion"), "{card:?}");

    assert_eq!(c.ask("pause agent").await.title, "agent paused");
    assert_eq!(
        c.agent().await.status_detail.as_deref(),
        Some("Paused from chat")
    );
    c.rt()
        .call(|r| r.set_agent_mode("agent", true))
        .await
        .unwrap()
        .unwrap();
    let card = c.ask("mode agent signal").await;
    assert!(card.buttons.is_empty(), "{card:?}");
    assert_eq!(c.agent().await.execution_mode, "SIGNAL");
    let log = c.logged().await;
    assert!(
        log.contains("chat acme user 42 in 42: pause agent -> done"),
        "{log}"
    );
    c.end().await;
}

/// What turns trading off needs nothing it does not name: a list that cannot be read stops neither.
#[tokio::test]
async fn stopping_works_when_agents_and_suggestions_cannot_be_read() {
    for line in ["stop_all", "disarm okx"] {
        let c = Chat::new(ALL).await;
        let account = c.connect("OKX_LIVE").await;
        c.arm(&account).await;
        c.w.db(|conn| {
            conn.execute_batch(
                "ALTER TABLE agents RENAME TO agents_gone;
                 ALTER TABLE decisions RENAME TO decisions_gone;",
            )
            .unwrap();
        })
        .await;
        c.ask(line).await;
        let status = c.w.ok("GET", "/api/exchange/status", None).await;
        let armed = status.to_string().contains("\"armed\":true");
        assert!(!armed, "{line}: {status}");
        c.end().await;
    }
}

#[tokio::test]
async fn what_was_refused_is_logged_by_its_name_only() {
    let c = Chat::new(ALL).await;
    c.ask("agent looks-like-a-password").await;
    let log = c.logged().await;
    assert!(log.contains("42: agent -> refused"), "{log}");
    assert!(!log.contains("looks-like-a-password"), "{log}");
    c.end().await;
}

#[tokio::test]
async fn a_busy_agents_mode_is_not_changed() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "AUTO").await;
    c.model.held.store(true, Ordering::SeqCst);
    let rt = c.rt().clone();
    let running = tokio::spawn(async move { cycle(&rt).await });
    until("the model is asked", async || {
        !c.model.model.prompts().is_empty()
    })
    .await;
    let card = c.ask("mode agent signal").await;
    assert_eq!(card.title, "That did not work");
    assert_eq!(c.agent().await.execution_mode, "AUTO");
    c.model.release.notify_waiters();
    running.await.unwrap();
    c.end().await;
}

// ---- confirming ---------------------------------------------------------------------------------

#[tokio::test]
async fn close_asks_then_closes() {
    let c = Chat::new(ALL).await;
    c.place(&c.main, "BUY", "0.01").await;
    let question = c.ask("close main btc").await;
    let text = said(&question);
    assert!(text.starts_with("Close this position?"), "{text}");
    assert!(text.contains("Pair: LONG BTCUSDT\nSize: 0.01"), "{text}");
    assert_eq!(c.positions(&c.main).await.len(), 1);
    let confirm = button(&question, "confirm:");
    assert_eq!(c.press(&confirm).await.title, "Position closed");
    assert!(c.positions(&c.main).await.is_empty());
    let again = c.press(&confirm).await;
    assert!(again.title.starts_with("This button was used"), "{again:?}");
    let log = c.logged().await;
    assert!(
        log.contains("close main btc -> asked for confirmation"),
        "{log}"
    );
    assert!(
        log.contains("confirm close main btc -> order filled"),
        "{log}"
    );
    let code = confirm.strip_prefix("confirm:").unwrap();
    assert!(!log.contains(code), "{log}");
    c.end().await;
}

#[tokio::test]
async fn a_close_that_changed_is_refused() {
    let c = Chat::new(ALL).await;
    c.place(&c.main, "BUY", "0.01").await;
    let grown = c.ask("close Main BTCUSDT").await;
    c.place(&c.main, "BUY", "0.01").await;
    let card = c.press(&button(&grown, "confirm:")).await;
    assert!(card.title.starts_with("This changed"), "{card:?}");
    assert_eq!(c.positions(&c.main).await[0]["quantity"], "0.02");

    let reopened = c.ask("close Main BTCUSDT").await;
    c.confirmed("close Main BTCUSDT").await;
    let card = c.press(&button(&reopened, "confirm:")).await;
    assert!(
        said(&card).contains("There is no such position"),
        "{card:?}"
    );
    c.place(&c.main, "BUY", "0.02").await;
    let another = c.ask("close Main BTCUSDT").await;
    c.confirmed("close Main BTCUSDT").await;
    // The same pair, side and size, but not the position that was asked about.
    c.place(&c.main, "BUY", "0.02").await;
    let card = c.press(&button(&another, "confirm:")).await;
    assert!(card.title.starts_with("This changed"), "{card:?}");
    assert_eq!(c.positions(&c.main).await.len(), 1);
    c.end().await;
}

/// The position may change after the press was checked: the engine that closes it looks again.
#[tokio::test]
async fn only_the_agreed_size_is_closed() {
    let c = Chat::new(ALL).await;
    let okx = c.connect("OKX_LIVE").await;
    c.arm(&okx).await;
    for (account, size, other) in [(&c.main, "0.01", "0.005"), (&okx, "0.001", "0.002")] {
        c.place(account, "BUY", size).await;
        let engine = c.rt().execution(account).await.unwrap();
        let id = c.positions(account).await[0]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let close = |agreed: &str| {
            engine.close_position(
                account.clone(),
                "BTCUSDT".into(),
                1.0,
                uuid::Uuid::new_v4().to_string(),
                Some(ClosePosition {
                    id: id.clone(),
                    agreed: Some(agreed.into()),
                }),
            )
        };
        let refused = close(other).await.unwrap_err();
        assert!(refused.message().contains("has changed"), "{refused:?}");
        assert_eq!(c.positions(account).await[0]["quantity"], size);
        // The same number, written another way.
        close(&format!("{size}0")).await.unwrap();
        assert!(c.positions(account).await.is_empty());
    }
    c.end().await;
}

/// Its first order may still fill, so there is no second one until that is known.
#[tokio::test]
async fn a_close_waits_for_an_unanswered_one() {
    let c = Chat::new(ALL).await;
    let account = c.connect("OKX_LIVE").await;
    c.arm(&account).await;
    c.place(&account, "BUY", "0.001").await;
    let first = c.ask("close OKX BTCUSDT").await;
    let second = c.ask("close OKX BTCUSDT").await;
    c.okx.state().drop_next_request = true;
    let card = c.press(&button(&first, "confirm:")).await;
    assert!(card.title.starts_with("Close order sent"), "{card:?}");
    let sent = c.okx.state().placed.len();
    let card = c.press(&button(&second, "confirm:")).await;
    assert!(
        said(&card).contains("earlier order to close this position"),
        "{card:?}"
    );
    assert_eq!(c.okx.state().placed.len(), sent);
    c.end().await;
}

#[tokio::test]
async fn cancel_does_nothing() {
    let c = Chat::new(ALL).await;
    c.place(&c.main, "BUY", "0.01").await;
    let question = c.ask("close Main BTCUSDT").await;
    let card = c.press(&button(&question, "cancel:")).await;
    assert!(card.title.starts_with("Cancelled"), "{card:?}");
    let late = c.press(&button(&question, "confirm:")).await;
    assert!(late.title.starts_with("This button was used"), "{late:?}");
    assert_eq!(c.positions(&c.main).await.len(), 1);
    c.end().await;
}

#[tokio::test]
async fn confirm_checks_the_user_again() {
    let c = Chat::new(ALL).await;
    c.place(&c.main, "BUY", "0.01").await;
    let question = c.ask("close Main BTCUSDT").await;
    c.w.db(|conn| {
        conn.execute("UPDATE integration_plugins SET scopes='[\"read\"]'", [])
            .unwrap()
    })
    .await;
    let card = c.press(&button(&question, "confirm:")).await;
    assert_eq!(card.title, "This plugin may not do that");

    let all = serde_json::to_string(ALL).unwrap();
    c.w.db(move |conn| {
        conn.execute("UPDATE integration_plugins SET scopes=?", [all])
            .unwrap()
    })
    .await;
    let question = c.ask("close Main BTCUSDT").await;
    let nobody = json!({ "users": [], "chats": [] });
    c.w.ok("PUT", "/api/integrations/acme/access", Some(nobody))
        .await;
    let origin = c.origin();
    let events = c.w.plugin.status.lock().unwrap().clone().unwrap();
    events.press(origin.clone(), button(&question, "confirm:"));
    assert_eq!(c.answer_to(&origin).await, Answer::Denied);
    assert_eq!(c.positions(&c.main).await.len(), 1);
    c.end().await;
}

#[tokio::test]
async fn a_question_is_gone_with_the_plugin() {
    let c = Chat::new(ALL).await;
    c.place(&c.main, "BUY", "0.01").await;
    let question = c.ask("close Main BTCUSDT").await;
    c.w.enable(false).await;
    c.w.enable(true).await;
    until("it runs again", async || c.w.plugin.count("configure") == 2).await;
    let card = c.press(&button(&question, "confirm:")).await;
    assert!(card.title.starts_with("This button was used"), "{card:?}");
    assert_eq!(c.positions(&c.main).await.len(), 1);
    c.end().await;
}

#[tokio::test]
async fn a_question_is_gone_when_the_plugin_crashed() {
    let c = Chat::new(ALL).await;
    c.place(&c.main, "BUY", "0.01").await;
    let question = c.ask("close main btc").await;
    c.w.plugin.crash.notify_one();
    until("it runs again", async || c.w.plugin.count("configure") == 2).await;
    let card = c.press(&button(&question, "confirm:")).await;
    assert!(card.title.starts_with("This button was used"), "{card:?}");
    assert_eq!(c.positions(&c.main).await.len(), 1);
    c.end().await;
}

#[tokio::test]
async fn start_resume_and_auto_ask_first() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "SIGNAL").await;
    let question = c.ask("start agent").await;
    assert!(said(&question).contains("Account: Main (Paper)\nMode: SIGNAL"));
    assert!(!c.agent().await.running);
    let card = c.press(&button(&question, "confirm:")).await;
    assert_eq!(card.title, "agent started");
    assert!(c.agent().await.running);
    c.ask("pause agent").await;
    assert_eq!(c.confirmed("resume agent").await.title, "agent resumed");
    // Between the question and the answer it became one that trades.
    c.ask("pause agent").await;
    let question = c.ask("start agent").await;
    let card = c.confirmed("mode agent auto").await;
    assert!(card.title.contains("AUTO"), "{card:?}");
    assert_eq!(c.agent().await.execution_mode, "AUTO");
    let card = c.press(&button(&question, "confirm:")).await;
    assert!(card.title.starts_with("This changed"), "{card:?}");
    assert!(!c.agent().await.running);
    c.end().await;
}

#[tokio::test]
async fn execute_needs_an_armed_account_and_keeps_the_suggestion() {
    let c = Chat::new(ALL).await;
    let account = c.connect("OKX_LIVE").await;
    add_agent(c.rt(), &account, &["BTCUSDT"], "SIGNAL").await;
    let long = decision("BTCUSDT", "LONG", Some(69_000.), None).to_string();
    c.model.model.answer(long);
    let record = cycle(c.rt()).await;
    assert_eq!(record["outcome"], "SIGNAL", "{record}");
    let press = format!("execute:{}", record["id"].as_str().unwrap());
    let card = c.press(&press).await;
    assert!(said(&card).contains("OKX is not armed"), "{card:?}");
    c.arm(&account).await;
    let question = c.press(&press).await;
    let text = said(&question);
    assert!(text.contains("Account: OKX (Live) · Armed"), "{text}");
    assert!(text.contains("Action: LONG"), "{text}");
    assert!(text.contains("Stop: 69,000"), "{text}");
    assert_eq!(c.okx.state().placed.len(), 0);
    let card = c.press(&button(&question, "confirm:")).await;
    assert!(said(&card).contains("Outcome: "), "{card:?}");
    assert_eq!(c.okx.state().placed.len(), 1);
    let card = c.press(&press).await;
    assert!(said(&card).contains("no longer pending"), "{card:?}");
    c.end().await;
}

#[tokio::test]
async fn a_suggestion_being_executed_is_not_dismissed() {
    let c = Chat::new(ALL).await;
    let account = c.connect("OKX_LIVE").await;
    c.arm(&account).await;
    add_agent(c.rt(), &account, &["BTCUSDT"], "SIGNAL").await;
    let long = decision("BTCUSDT", "LONG", Some(69_000.), None).to_string();
    c.model.model.answer(long);
    let id = cycle(c.rt()).await["id"].as_str().unwrap().to_string();
    let question = c.press(&format!("execute:{id}")).await;
    let hold = c.okx.hold_next("POST", "/trade/order");
    let origin = c.origin();
    let events = c.w.plugin.status.lock().unwrap().clone().unwrap();
    events.press(origin.clone(), button(&question, "confirm:"));
    let reached = tokio::time::timeout(Duration::from_secs(20), hold.reached());
    reached.await.expect("the order reaches OKX");
    let card = c.press(&format!("dismiss:{id}")).await;
    hold.release();
    assert_eq!(card.title, "That did not work");
    assert!(said(&card).contains("being executed"), "{card:?}");
    let done = c.card_for(&origin).await;
    assert!(said(&done).contains("Outcome: EXECUTED"), "{done:?}");
    c.end().await;
}

#[tokio::test]
async fn a_disarmed_agent_is_not_started() {
    let c = Chat::new(ALL).await;
    let account = c.connect("OKX_LIVE").await;
    add_agent(c.rt(), &account, &["BTCUSDT"], "AUTO").await;
    let card = c.ask("start agent").await;
    assert_eq!(card.title, "That did not work");
    assert!(card.buttons.is_empty(), "{card:?}");
    c.end().await;
}

#[tokio::test]
async fn an_order_is_finished_when_the_plugin_dies() {
    let c = Chat::new(ALL).await;
    let account = c.connect("OKX_LIVE").await;
    c.arm(&account).await;
    c.place(&account, "BUY", "0.001").await;
    let before = c.okx.state().placed.len();
    let question = c.ask("close OKX BTCUSDT").await;
    let hold = c.okx.hold_next("POST", "/trade/order");
    let origin = c.origin();
    let events = c.w.plugin.status.lock().unwrap().clone().unwrap();
    events.press(origin, button(&question, "confirm:"));
    let reached = tokio::time::timeout(Duration::from_secs(20), hold.reached());
    reached.await.expect("the order reaches OKX");
    c.w.plugin.crash.notify_one();
    until("it runs again", async || c.w.plugin.count("configure") == 2).await;
    hold.release();
    until("the order is logged", async || {
        c.logged()
            .await
            .contains("confirm close OKX BTCUSDT -> order")
    })
    .await;
    assert_eq!(c.okx.state().placed.len(), before + 1);
    c.end().await;
}

// ---- messages to agents -------------------------------------------------------------------------

#[tokio::test]
async fn a_paper_agent_is_told_at_once() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "AUTO").await;
    let card = c.ask("tell agent mind the\nnews tonight").await;
    assert_eq!(card.title, "agent answered");
    assert!(said(&card).contains("BTCUSDT HOLD: HOLD\ntest"), "{card:?}");
    let prompts = c.model.model.prompts();
    assert_eq!(prompts.len(), 1);
    assert!(
        prompts[0].contains("mind the\nnews tonight"),
        "{}",
        prompts[0]
    );
    let log = c.logged().await;
    assert!(log.contains("tell (27 characters) -> HOLD"), "{log}");
    assert!(!log.contains("news tonight"), "{log}");
    c.end().await;
}

/// It looks for pairs at its next scan, not because someone told it something.
#[tokio::test]
async fn an_agent_without_pairs_is_not_told() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "SIGNAL").await;
    for pairs in [vec![], vec!["BTCUSDT".to_string()]] {
        let none = pairs.is_empty();
        let mut agent = c.agent().await;
        // A scan is due.
        let auto = json!({"maxPairs": 3, "scanHours": 4, "exclude": []});
        agent.auto_pairs = serde_json::from_value(auto).unwrap();
        agent.set_pairs(pairs);
        c.w.db(move |conn| rows::save_agent(conn, &agent).unwrap())
            .await;
        let card = c.ask("tell agent hello").await;
        if none {
            let why = "This agent has no pairs now. It looks for some at its next scan.";
            assert!(said(&card).contains(why), "{card:?}");
        } else {
            assert_eq!(card.title, "agent answered");
        }
        assert_eq!(c.model.model.prompts().len(), usize::from(!none));
        let auto = c.agent().await.auto_pairs.unwrap();
        assert_eq!((auto.failures, auto.problem), (0, None));
    }
    c.end().await;
}

#[tokio::test]
async fn an_armed_auto_agent_needs_confirmation() {
    let c = Chat::new(ALL).await;
    let account = c.connect("OKX_LIVE").await;
    add_agent(c.rt(), &account, &["BTCUSDT"], "AUTO").await;
    c.arm(&account).await;
    let question = c.ask("tell agent buy more").await;
    assert!(said(&question).contains("buy more"), "{question:?}");
    assert!(said(&question).contains("Pair: BTCUSDT"), "{question:?}");
    assert!(c.model.model.prompts().is_empty());
    // Not on a pair the question did not name.
    for symbol in ["ETHUSDT", "BTCUSDT"] {
        let mut agent = c.agent().await;
        agent.symbol = symbol.into();
        agent.symbols = vec![symbol.into()];
        c.w.db(move |conn| rows::save_agent(conn, &agent).unwrap())
            .await;
        if symbol == "ETHUSDT" {
            let card = c.press(&button(&question, "confirm:")).await;
            assert!(card.title.starts_with("This changed"), "{card:?}");
            assert!(c.model.model.prompts().is_empty());
        }
    }
    let card = c.confirmed("tell agent buy more").await;
    assert_eq!(card.title, "agent answered");
    assert_eq!(c.model.model.prompts().len(), 1);
    c.end().await;
}

/// The check, the message and the cycle are one step: there is nothing between them to arm in.
#[tokio::test(flavor = "multi_thread")]
async fn arming_meanwhile_asks_for_confirmation() {
    let c = Chat::new(ALL).await;
    let account = c.connect("OKX_LIVE").await;
    add_agent(c.rt(), &account, &["BTCUSDT"], "AUTO").await;
    let id = account.clone();
    // Disarmed when the command arrives, armed before it is looked at.
    let (resume, armed) = c.busy_until(move |r| arm_now(r, &id).unwrap()).await;
    let told = c.origin();
    c.send(&told, "tell agent buy more");
    tokio::time::sleep(Duration::from_millis(200)).await;
    resume.send(()).unwrap();
    armed.await.unwrap();
    let card = c.card_for(&told).await;
    assert!(!card.buttons.is_empty(), "{card:?}");
    assert!(c.model.model.prompts().is_empty());
    c.end().await;
}

/// Armed while the model thinks: what was said without a confirmation places no order, for
/// either way a cycle is decided.
#[tokio::test]
async fn arming_during_the_cycle_places_no_order() {
    for symbols in [&["BTCUSDT"][..], &["BTCUSDT", "ETHUSDT"]] {
        let c = Chat::new(ALL).await;
        let account = c.connect("OKX_LIVE").await;
        add_agent(c.rt(), &account, symbols, "AUTO").await;
        let long = decision("BTCUSDT", "LONG", Some(69_000.), None);
        let answer = if symbols.len() == 1 {
            long
        } else {
            json!({ "decisions": [long, decision("ETHUSDT", "HOLD", None, None)] })
        };
        c.model.model.answer(answer.to_string());
        c.model.held.store(true, Ordering::SeqCst);
        let origin = c.origin();
        c.send(&origin, "tell agent go long now");
        until("the model is asked", async || {
            !c.model.model.prompts().is_empty()
        })
        .await;
        c.arm(&account).await;
        c.model.release.notify_one();
        let card = c.card_for(&origin).await;
        assert!(said(&card).contains("without a confirmation"), "{card:?}");
        assert!(c.okx.state().placed.is_empty());
        c.end().await;
    }
}

/// The cycle that was begun with a message is over when its work panics.
#[tokio::test]
async fn a_message_does_not_outlive_a_cycle_that_panicked() {
    let c = Chat::with(ALL, |options| {
        let usual = options.provider_factory.take().unwrap();
        let panicked = AtomicBool::new(false);
        options.provider_factory = Some(Arc::new(move |kind, config| {
            assert!(panicked.swap(true, Ordering::SeqCst), "panics once");
            usual(kind, config)
        }));
    })
    .await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "SIGNAL").await;
    let card = c.ask("tell agent hunter2").await;
    assert!(said(&card).contains("ended early"), "{card:?}");
    assert_eq!(c.agent().await.status, "IDLE");
    cycle(c.rt()).await;
    let prompts = c.model.model.prompts();
    assert_eq!(prompts.len(), 1);
    assert!(!prompts[0].contains("hunter2"), "{}", prompts[0]);
    c.end().await;
}

#[tokio::test]
async fn a_model_that_failed_did_not_answer() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "SIGNAL").await;
    c.model.broken.store(true, Ordering::SeqCst);
    let card = c.ask("tell agent hello").await;
    assert_eq!(card.title, "That did not work");
    assert!(said(&card).contains("AI_ERROR"), "{card:?}");
    c.end().await;
}

/// [`OkxFeed`] without a price for `NOPEUSDT`.
struct Unpriced;

impl LiveFeed for Unpriced {
    fn track(&self, _: &str) {}
    fn untrack(&self, _: &str) {}
    fn get_quote(&self, symbol: &str) -> Option<Quote> {
        (symbol != "NOPEUSDT").then(|| OkxFeed.get_quote(symbol))?
    }
    fn status(&self) -> FeedStatus {
        OkxFeed.status()
    }
    fn candles<'a>(
        &'a self,
        symbol: &'a str,
        timeframe: Timeframe,
        limit: usize,
    ) -> FeedResult<'a, Vec<Candle>> {
        OkxFeed.candles(symbol, timeframe, limit)
    }
}

/// A pair the model was never asked about does not make an answer of a failed request.
#[tokio::test]
async fn a_model_that_failed_for_the_only_readable_pair_did_not_answer() {
    let c = Chat::with(ALL, |options| options.live = Arc::new(Unpriced)).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT", "NOPEUSDT"], "SIGNAL").await;
    c.model.broken.store(true, Ordering::SeqCst);
    let card = c.ask("tell agent hello").await;
    assert_eq!(card.title, "That did not work");
    let text = said(&card);
    assert!(text.contains("AI_ERROR"), "{text}");
    assert!(text.contains("DATA_ERROR"), "{text}");
    c.end().await;
}

/// Saying "disarmed" of an account whose agents trade on would be false.
#[tokio::test]
async fn only_a_real_account_is_disarmed() {
    let c = Chat::new(ALL).await;
    c.connect("OKX_DEMO").await;
    for account in ["okx", "main"] {
        let card = c.ask(&format!("disarm {account}")).await;
        assert!(said(&card).contains("pause its agents"), "{card:?}");
        assert!(!said(&card).contains("is disarmed"), "{card:?}");
    }
    c.end().await;
}

#[tokio::test]
async fn a_busy_agent_refuses_and_keeps_nothing() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "SIGNAL").await;
    c.model.held.store(true, Ordering::SeqCst);
    let rt = c.rt().clone();
    let running = tokio::spawn(async move { cycle(&rt).await });
    until("the model is asked", async || {
        !c.model.model.prompts().is_empty()
    })
    .await;
    let card = c.ask("tell agent hunter2").await;
    assert!(said(&card).contains("This agent is busy"), "{card:?}");
    c.model.held.store(false, Ordering::SeqCst);
    c.model.release.notify_waiters();
    running.await.unwrap();
    cycle(c.rt()).await;
    let prompts = c.model.model.prompts();
    assert_eq!(prompts.len(), 2);
    assert!(prompts.iter().all(|prompt| !prompt.contains("hunter2")));
    c.end().await;
}

#[tokio::test]
async fn a_message_its_cycle_did_not_read_is_gone() {
    let c = Chat::new(ALL).await;
    let account = c.connect("OKX_LIVE").await;
    add_agent(c.rt(), &account, &["BTCUSDT"], "SIGNAL").await;
    let path = format!("/api/exchange/okx/{account}/disconnect");
    c.w.ok("POST", &path, Some(json!({}))).await;
    let card = c.ask("tell agent hunter2").await;
    assert_eq!(card.title, "agent did not read your message");
    assert!(said(&card).contains("not connected"), "{card:?}");
    let main = c.main.clone();
    c.rt()
        .call(move |r| {
            let mut agent = r.require_agent("agent").unwrap();
            agent.account_id = main;
            rows::save_agent(r.connection(), &agent).unwrap();
        })
        .await
        .unwrap();
    cycle(c.rt()).await;
    let prompts = c.model.model.prompts();
    assert_eq!(prompts.len(), 1);
    assert!(!prompts[0].contains("hunter2"));
    c.end().await;
}

#[tokio::test]
async fn an_agent_with_two_pairs_answers_for_both() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT", "ETHUSDT"], "SIGNAL").await;
    let hold = |symbol| decision(symbol, "HOLD", None, None);
    let both = json!({ "decisions": [hold("BTCUSDT"), hold("ETHUSDT")] });
    c.model.model.answer(both.to_string());
    let card = c.ask("tell agent hello").await;
    let text = said(&card);
    assert!(text.contains("BTCUSDT HOLD"), "{text}");
    assert!(text.contains("ETHUSDT HOLD"), "{text}");
    c.end().await;
}

// ---- charts -------------------------------------------------------------------------------------

#[tokio::test]
async fn chart_answers_with_an_image() {
    let c = Chat::new(ALL).await;
    c.place(&c.main, "BUY", "0.01").await;
    for (line, has_account) in [("chart btc", false), ("chart BTCUSDT 15m main", true)] {
        let origin = c.origin();
        c.send(&origin, line);
        let Answer::Card { card, image } = c.answer_to(&origin).await else {
            panic!("denied");
        };
        assert!(card.title.starts_with("BTCUSDT · "), "{card:?}");
        let text = said(&card);
        assert!(text.contains("Last price: 70,000"), "{text}");
        assert!(text.contains("Times are UTC."), "{text}");
        assert_eq!(text.contains("Account: Main (Paper)"), has_account);
        // A PNG's first bytes, in base64.
        assert!(image.unwrap().starts_with("iVBORw0KGgo"), "{line}");
    }
    let card = c.ask("chart nothing").await;
    assert!(card.title.contains("lists “NOTHING”"), "{card:?}");
    c.end().await;
}

// ---- suggestions --------------------------------------------------------------------------------

/// The values of the buttons on a new suggestion's card, and the suggestion's id.
async fn suggested(c: &Chat) -> (Vec<String>, String) {
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "SIGNAL").await;
    let long = decision("BTCUSDT", "LONG", Some(69_000.), None).to_string();
    c.model.model.answer(long);
    c.w.reachable_places().await;
    let mut routing = c.w.notifications().await["routing"].clone();
    routing["signalNew"] = json!({
        "desktop": "off", "discord": "off",
        "plugins": { "acme/room": "on" }
    });
    assert_eq!(c.w.send("PUT", ROUTING, Some(routing)).await.0, 200);
    let record = cycle(c.rt()).await;
    until("the card arrives", async || {
        !c.w.plugin.cards.lock().unwrap().is_empty()
    })
    .await;
    let card = c.w.plugin.cards.lock().unwrap()[0].3.clone();
    let values = card
        .buttons
        .into_iter()
        .map(|button| button.value)
        .collect();
    (values, record["id"].as_str().unwrap().to_string())
}

#[tokio::test]
async fn a_suggestion_has_the_buttons_its_plugin_may_use() {
    for (scopes, kinds) in [
        (&["notify"][..], &[][..]),
        (&["notify", "act"], &["dismiss"]),
        (ALL, &["execute", "dismiss"]),
    ] {
        let c = Chat::new(scopes).await;
        let (values, id) = suggested(&c).await;
        let expected: Vec<String> = kinds.iter().map(|kind| format!("{kind}:{id}")).collect();
        assert_eq!(values, expected);
        c.end().await;
    }
}

#[tokio::test]
async fn execute_from_a_button_still_asks() {
    let c = Chat::new(ALL).await;
    let (values, id) = suggested(&c).await;
    let question = c.press(&values[0]).await;
    assert_eq!(c.positions(&c.main).await.len(), 0);
    c.press(&button(&question, "confirm:")).await;
    assert_eq!(c.positions(&c.main).await.len(), 1);
    let card = c.press(&values[1]).await;
    assert!(said(&card).contains("no longer pending"), "{card:?}");
    let log = c.logged().await;
    assert!(
        log.contains(&format!("execute {id} (button) -> asked")),
        "{log}"
    );
    c.end().await;
}

#[tokio::test]
async fn a_button_on_an_expired_suggestion_says_so() {
    let c = Chat::new(ALL).await;
    let (values, _) = suggested(&c).await;
    c.w.db(|conn| {
        let expired = "UPDATE decisions SET body=json_set(body, '$.signalExpiresAt', 1)";
        conn.execute(expired, []).unwrap()
    })
    .await;
    let card = c.press(&values[0]).await;
    assert!(card.buttons.is_empty(), "{card:?}");
    assert_eq!(card.title, "That did not work");
    assert_eq!(c.positions(&c.main).await.len(), 0);
    c.end().await;
}

#[tokio::test]
async fn a_made_up_value_is_refused() {
    let c = Chat::new(ALL).await;
    for value in ["arm:1", "close:x", "stop_all", "confirm:", "confirm:x"] {
        let card = c.press(value).await;
        assert!(card.title.starts_with("This button was used"), "{value}");
    }
    let card = c.press("execute:").await;
    assert_eq!(card.title, "That did not work");
    c.end().await;
}

// ---- open commands ------------------------------------------------------------------------------

impl Chat {
    /// Someone not on the list, in the listed group.
    fn stranger(&self) -> Origin {
        Origin {
            user: "7".into(),
            chat: "-100".into(),
            private: false,
            ..self.origin()
        }
    }

    /// Opens `open` to everyone in the listed group.
    async fn open(&self, open: &[&str]) {
        let access = json!({
            "users": [{ "id": "42", "label": "Me", "ping": false }],
            "chats": [{ "id": "-100", "label": "Group" }],
            "open": open,
        });
        self.w
            .ok("PUT", "/api/integrations/acme/access", Some(access))
            .await;
    }
}

#[tokio::test]
async fn help_lists_only_what_that_person_may_use() {
    let c = Chat::new(ALL).await;
    c.open(&["chart", "trades"]).await;
    let stranger = c.stranger();
    c.send(&stranger, "help");
    let help = said(&c.card_for(&stranger).await);
    assert!(help.contains("chart <symbol> [timeframe]"), "{help}");
    assert!(help.contains("trades [account]"), "{help}");
    assert!(
        !help.contains("status") && !help.contains("close"),
        "{help}"
    );
    // With only accounts' charts open, a chart must name one.
    c.open(&["chart_account"]).await;
    let stranger = c.stranger();
    c.send(&stranger, "help");
    let help = said(&c.card_for(&stranger).await);
    assert!(
        help.contains("chart <symbol> [timeframe] <account>"),
        "{help}"
    );
    // The owner still sees everything.
    assert!(said(&c.ask("help").await).contains("close"));
    // A closed command gets nothing at all.
    let asked = c.stranger();
    c.send(&asked, "status");
    assert_eq!(c.answer_to(&asked).await, Answer::Denied);
    c.end().await;
}

#[tokio::test]
async fn a_stranger_sees_no_buttons() {
    let c = Chat::new(ALL).await;
    c.open(&["signals"]).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "SIGNAL").await;
    let long = decision("BTCUSDT", "LONG", Some(69_000.), None).to_string();
    c.model.model.answer(long);
    let signal = cycle(c.rt()).await["id"].as_str().unwrap().to_string();
    let stranger = c.stranger();
    c.send(&stranger, "signals");
    let card = c.card_for(&stranger).await;
    assert!(said(&card).contains("LONG BTCUSDT"), "{card:?}");
    assert!(card.buttons.is_empty(), "{card:?}");
    // Nor can one press what the owner was shown.
    let pressed = c.stranger();
    let events = c.w.plugin.status.lock().unwrap().clone().unwrap();
    events.press(pressed.clone(), format!("execute:{signal}"));
    assert_eq!(c.answer_to(&pressed).await, Answer::Denied);
    c.end().await;
}

#[tokio::test]
async fn trades_of_one_time_show_the_last_recorded_first() {
    let c = Chat::new(ALL).await;
    for n in 1..=8 {
        c.place(&c.main, "BUY", &format!("0.0{n}")).await;
    }
    c.rt()
        .call(|r| {
            let sql = "UPDATE fills SET ts=(SELECT max(ts) FROM fills)";
            assert_eq!(r.connection().execute(sql, []).unwrap(), 8);
        })
        .await
        .unwrap();
    let card = c.ask("trades").await;
    let sizes: Vec<_> = card
        .fields
        .iter()
        .map(|field| field.value.lines().next().unwrap().to_string())
        .collect();
    let wanted: Vec<_> = (1..=8).rev().map(|n| format!("Quantity: 0.0{n}")).collect();
    assert_eq!(sizes, wanted);
    c.end().await;
}

#[tokio::test]
async fn trades_shows_the_last_fills_newest_first() {
    let c = Chat::new(ALL).await;
    let other = new_account(&c.w, "Other one").await;
    assert_eq!(said(&c.ask("trades").await), "Recent trades\nNo trades yet");
    for n in 1..=6 {
        c.place(&c.main, "BUY", &format!("0.0{n}")).await;
        // Two accounts' fills of the same millisecond have no order.
        tokio::time::sleep(Duration::from_millis(2)).await;
        c.place(&other, "SELL", &format!("0.0{n}")).await;
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let card = c.ask("trades").await;
    assert_eq!(card.fields.len(), 10, "{card:?}");
    // Newest first: the last order was Other one's 0.06.
    assert!(
        card.fields[0].name.contains("SELL BTCUSDT · Other one"),
        "{card:?}"
    );
    assert!(card.fields[0].value.contains("Quantity: 0.06"), "{card:?}");
    assert!(card.fields[0].value.contains("Price: "), "{card:?}");
    assert!(card.fields[0].value.contains("Fee: "), "{card:?}");
    let main = c.ask("trades main").await;
    assert_eq!(main.fields.len(), 6, "{main:?}");
    assert!(
        main.fields.iter().all(|f| f.name.contains("Main")),
        "{main:?}"
    );
    assert!(c
        .ask("trades nowhere")
        .await
        .title
        .starts_with("No account"));
    c.end().await;
}

#[tokio::test]
async fn open_commands_from_strangers_are_counted_not_named() {
    let c = Chat::new(ALL).await;
    c.open(&["trades"]).await;
    let stranger = c.stranger();
    c.send(&stranger, "trades");
    assert_eq!(c.card_for(&stranger).await.title, "Recent trades");
    let log = c.logged().await;
    assert!(
        log.contains("1 open commands from people not on the list"),
        "{log}"
    );
    assert!(!log.contains("user 7"), "{log}");
    c.end().await;
}

#[tokio::test]
async fn an_unreadable_list_opens_nothing() {
    let c = Chat::new(ALL).await;
    c.rt()
        .call(|r| {
            let sql = "UPDATE integration_plugins SET access='not json' WHERE id='acme'";
            r.connection().execute(sql, []).unwrap();
        })
        .await
        .unwrap();
    let stranger = c.stranger();
    c.send(&stranger, "chart BTCUSDT");
    assert_eq!(c.answer_to(&stranger).await, Answer::Denied);
    c.end().await;
}

// ---- choosing from a list -----------------------------------------------------------------------

impl Chat {
    /// The choices `origin` is offered for `option` of `name`, having typed `typed`.
    async fn suggest(&self, origin: &Origin, name: &str, option: &str, typed: &str) -> Vec<Choice> {
        let events = self.w.plugin.status.lock().unwrap().clone().unwrap();
        events.suggest(origin.clone(), name.into(), option.into(), typed.into());
        match self.answer_to(origin).await {
            Answer::Choices { choices } => choices,
            other => panic!("{other:?}"),
        }
    }
}

fn ids(choices: &[Choice]) -> Vec<&str> {
    choices.iter().map(|choice| choice.value.as_str()).collect()
}

#[tokio::test]
async fn agents_are_offered_with_nothing_typed() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "SIGNAL").await;
    let offered = c.suggest(&c.origin(), "agent", "agent", "").await;
    assert_eq!(
        offered,
        [Choice {
            name: "agent".into(),
            value: "agent".into()
        }]
    );
    assert!(c
        .suggest(&c.origin(), "pause", "agent", "zzz")
        .await
        .is_empty());
    let accounts = c.suggest(&c.origin(), "positions", "account", "MA").await;
    assert_eq!(ids(&accounts), [c.main.as_str()]);
    c.end().await;
}

#[tokio::test]
async fn symbols_with_a_position_come_first() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["SOLUSDT"], "SIGNAL").await;
    c.place(&c.main, "BUY", "0.01").await;
    let offered = c.suggest(&c.origin(), "chart", "symbol", "").await;
    assert_eq!(ids(&offered)[..2], ["BTCUSDT", "SOLUSDT"], "{offered:?}");
    assert!(offered.len() > 2 && offered.len() <= 25, "{offered:?}");
    let typed = c.suggest(&c.origin(), "chart", "symbol", "eth").await;
    assert!(
        typed.iter().all(|choice| choice.value.contains("ETH")),
        "{typed:?}"
    );
    assert!(!typed.is_empty());
    c.end().await;
}

#[tokio::test]
async fn a_stranger_is_offered_only_what_is_open() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "SIGNAL").await;
    c.open(&["chart", "agent"]).await;
    assert!(!c
        .suggest(&c.stranger(), "chart", "symbol", "")
        .await
        .is_empty());
    // Accounts only with an account's chart open; never agents or suggestions.
    assert!(c
        .suggest(&c.stranger(), "chart", "account", "")
        .await
        .is_empty());
    assert!(c
        .suggest(&c.stranger(), "agent", "agent", "")
        .await
        .is_empty());
    assert!(c
        .suggest(&c.stranger(), "execute", "signal", "")
        .await
        .is_empty());
    c.open(&["chart", "chart_account"]).await;
    assert_eq!(
        c.suggest(&c.stranger(), "chart", "account", "").await.len(),
        1
    );
    // An account's chart needs a symbol too.
    c.open(&["chart_account"]).await;
    let symbols = c.suggest(&c.stranger(), "chart", "symbol", "").await;
    assert!(!symbols.is_empty());
    // In a private chat, nothing.
    let private = Origin {
        chat: "7".into(),
        private: true,
        ..c.stranger()
    };
    assert!(c.suggest(&private, "chart", "symbol", "").await.is_empty());
    c.end().await;
}

#[tokio::test]
async fn a_command_without_its_agent_offers_the_agents() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "SIGNAL").await;
    let picker = c.ask("agent").await;
    assert_eq!(picker.title, "Which agent?");
    assert_eq!(picker.buttons.len(), 1);
    assert_eq!(
        (
            picker.buttons[0].label.as_str(),
            picker.buttons[0].value.as_str()
        ),
        ("agent", "agent:agent")
    );
    assert_eq!(
        c.press("agent:agent").await.title,
        c.ask("agent agent").await.title
    );
    // Pausing from a button is pausing.
    assert_eq!(button(&c.ask("pause").await, "pause:"), "pause:agent");
    assert_eq!(c.press("pause:agent").await.title, "agent paused");
    let log = c.logged().await;
    assert!(log.contains("pause agent -> done"), "{log}");
    c.end().await;
}

#[tokio::test]
async fn a_chosen_start_still_asks_to_confirm() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "SIGNAL").await;
    c.ask("pause agent").await;
    let question = c.press("start:agent").await;
    assert!(
        question
            .buttons
            .iter()
            .any(|b| b.value.starts_with("confirm:")),
        "{question:?}"
    );
    assert_eq!(
        c.agent().await.status_detail.as_deref(),
        Some("Paused from chat")
    );
    c.end().await;
}

#[tokio::test]
async fn a_chosen_tell_explains_how() {
    let c = Chat::new(ALL).await;
    add_agent(c.rt(), &c.main, &["BTCUSDT"], "SIGNAL").await;
    assert_eq!(button(&c.ask("tell").await, "tell:"), "tell:agent");
    let how = said(&c.press("tell:agent").await);
    assert!(how.contains("tell <agent> <text>"), "{how}");
    // Choosing a mode is a second choice.
    let modes = c.press("mode:agent").await;
    let values: Vec<_> = modes.buttons.iter().map(|b| b.value.as_str()).collect();
    assert_eq!(values, ["mode:agent signal", "mode:agent auto"]);
    c.end().await;
}

#[tokio::test]
async fn a_chart_offers_other_timeframes() {
    let c = Chat::new(ALL).await;
    let card = c.ask("chart BTCUSDT 4h").await;
    let values: Vec<_> = card.buttons.iter().map(|b| b.value.as_str()).collect();
    assert_eq!(values, ["chart:BTCUSDT 15m", "chart:BTCUSDT 1h"]);
    let main = c.ask("chart BTCUSDT 1h main").await;
    let values: Vec<_> = main.buttons.iter().map(|b| b.value.clone()).collect();
    assert_eq!(
        values,
        [
            format!("chart:BTCUSDT 15m {}", c.main),
            format!("chart:BTCUSDT 4h {}", c.main)
        ]
    );
    // Someone not on the list keeps the market chart's buttons, but not an account's.
    c.open(&["chart"]).await;
    let stranger = c.stranger();
    c.send(&stranger, "chart BTCUSDT");
    assert_eq!(c.card_for(&stranger).await.buttons.len(), 2);
    let pressed = c.stranger();
    let events = c.w.plugin.status.lock().unwrap().clone().unwrap();
    events.press(pressed.clone(), "chart:BTCUSDT 4h".into());
    assert!(c.card_for(&pressed).await.title.starts_with("BTCUSDT · "));
    let picked = c.stranger();
    c.send(&picked, "chart");
    let symbols = c.card_for(&picked).await;
    assert_eq!(symbols.title, "Which pair?");
    assert!(
        symbols
            .buttons
            .iter()
            .all(|b| b.value.starts_with("chart:")),
        "{symbols:?}"
    );
    c.end().await;
}

#[tokio::test]
async fn an_old_choice_for_something_gone_is_refused() {
    let c = Chat::new(ALL).await;
    let card = c.press("pause:agent_gone").await;
    assert!(card.title.starts_with("No agent"), "{card:?}");
    c.end().await;
}

#[tokio::test]
async fn suggestions_are_not_commands() {
    let c = Chat::new(ALL).await;
    for _ in 0..100 {
        c.suggest(&c.origin(), "chart", "symbol", "b").await;
    }
    assert_eq!(c.ask("status").await.title, "Status");
    let log = c.logged().await;
    assert!(!log.contains("suggest") && !log.contains("symbol"), "{log}");
    c.end().await;
}

/// Suggestions come on every key, and a plugin may be slow to take their answers: commands and
/// stopping never wait behind them.
#[tokio::test(flavor = "multi_thread")]
async fn suggestions_hold_up_no_command() {
    let c = Chat::new(ALL).await;
    c.w.plugin.slow_answers.store(true, Ordering::SeqCst);
    let events = c.w.plugin.status.lock().unwrap().clone().unwrap();
    for _ in 0..100 {
        events.suggest(c.origin(), "chart".into(), "symbol".into(), "b".into());
    }
    until("some suggestions are answered", async || {
        !c.w.plugin.answers.lock().unwrap().is_empty()
    })
    .await;
    let asked = c.origin();
    c.send(&asked, "status");
    assert_eq!(c.card_for(&asked).await.title, "Status");
    let stop = c.origin();
    c.send(&stop, "stop_all");
    assert_eq!(c.card_for(&stop).await.title, "Everything is stopped");
    c.w.plugin.release.notify_waiters();
    c.end().await;
}

/// The market chart opened to others shows them no account: neither does the order of its pairs.
#[tokio::test]
async fn a_stranger_is_not_shown_what_is_held() {
    let c = Chat::new(ALL).await;
    c.open(&["chart"]).await;
    let before = c.suggest(&c.stranger(), "chart", "symbol", "").await;
    add_agent(c.rt(), &c.main, &["SOLUSDT"], "SIGNAL").await;
    c.place(&c.main, "BUY", "0.01").await;
    let after = c.suggest(&c.stranger(), "chart", "symbol", "").await;
    assert_eq!(ids(&after), ids(&before));
    let mine = c.suggest(&c.origin(), "chart", "symbol", "").await;
    assert_eq!(ids(&mine)[..2], ["BTCUSDT", "SOLUSDT"], "{mine:?}");
    c.end().await;
}
