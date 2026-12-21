//! The serve loop of an integration plugin: a program that carries notifications to a chat
//! platform, and commands from it (`mochi_plugin_protocol::integration`). A plugin implements [`Integration`] and
//! passes it to [`serve_integration`].
//!
//! `configure` calls run one at a time in arrival order, so the last settings sent are the ones
//! in use. Everything else runs concurrently: a slow delivery holds up no other.

use std::collections::BTreeMap;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures_util::FutureExt;
/// The TLS settings of every MochiPrep client, for a plugin that brings its own.
pub use mochi_exchange::http::tls_config;
use mochi_plugin_protocol::integration::{
    Answer, Card, CardDelivery, ConnectionState, Destination, IntegrationEnvelope,
    IntegrationError, IntegrationEvent, IntegrationLine, IntegrationManifest, IntegrationReply,
    IntegrationRequest, Origin,
};
use mochi_plugin_protocol::messages::{Line, Outcome};
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use zeroize::{Zeroize, Zeroizing};

use crate::serve::{IdOnly, Output, UNREADABLE};

/// The read buffer's size, which holds the largest `configure` MochiPrep sends, so a token in it
/// is never left behind in a buffer that grew.
const LINE_CAPACITY: usize = 1 << 20;

/// What the owner set for this plugin.
pub struct Settings {
    /// The manifest's config fields by name. Wiped when dropped.
    pub config: BTreeMap<String, Zeroizing<String>>,
    /// The platform user ids the owner allows.
    pub users: Vec<String>,
    /// The chats the owner allows.
    pub chats: Vec<String>,
    /// The commands anyone in those chats may use: relay them from people not in `users` too.
    pub open: Vec<String>,
    /// What MochiPrep said it can do in `hello`, such as `suggest`.
    pub features: Vec<String>,
}

/// Tells MochiPrep what happens on the platform.
#[derive(Clone)]
pub struct EventSender(mpsc::UnboundedSender<IntegrationEvent>);

impl EventSender {
    /// How the connection is. `reason` is shown to the owner; never put a config value in it.
    pub fn status(&self, state: ConnectionState, reason: Option<String>) {
        let _ = self.0.send(IntegrationEvent::Status { state, reason });
    }

    /// Someone gave a command: `args` is everything after its `name`, as typed. The answer comes
    /// to [`Integration::respond`].
    pub fn command(&self, origin: Origin, name: String, args: String) {
        let _ = self
            .0
            .send(IntegrationEvent::Command { origin, name, args });
    }

    /// Someone pressed the button with this `value`. Answered as a command is.
    pub fn press(&self, origin: Origin, value: String) {
        let _ = self.0.send(IntegrationEvent::Press { origin, value });
    }

    /// Someone is filling in `option` of `name` and typed `typed`; the choices come to
    /// [`Integration::respond`]. Only when [`Settings::features`] has `suggest`.
    pub fn suggest(&self, origin: Origin, name: String, option: String, typed: String) {
        let event = IntegrationEvent::Suggest {
            origin,
            name,
            option,
            typed,
        };
        let _ = self.0.send(event);
    }
}

/// One chat platform's plugin.
pub trait Integration: Send + Sync + 'static {
    /// The program's name, which starts every line it logs.
    const PROGRAM: &'static str;

    /// What the plugin declares in its `hello` answer.
    fn manifest() -> IntegrationManifest;

    /// Takes the owner's settings, after every start and again whenever the owner changes them;
    /// they replace the earlier ones. Answer once they are taken, without waiting for a
    /// connection, and report that through `events`.
    fn configure(
        &self,
        settings: Settings,
        events: EventSender,
    ) -> impl Future<Output = Result<(), IntegrationError>> + Send;

    /// Where the plugin can post, for the allowed users and chats only.
    fn destinations(
        &self,
    ) -> impl Future<Output = Result<Vec<Destination>, IntegrationError>> + Send;

    /// Posts `card`. With [`CardDelivery::Ping`] it mentions `users`.
    fn deliver(
        &self,
        destination: String,
        delivery: CardDelivery,
        users: Vec<String>,
        card: Card,
    ) -> impl Future<Output = Result<(), IntegrationError>> + Send;

    /// Posts `answer` where the command or press named `interaction` was made. One that only
    /// relays notifications is never asked to.
    fn respond(
        &self,
        interaction: String,
        answer: Answer,
    ) -> impl Future<Output = Result<(), IntegrationError>> + Send {
        let _ = (interaction, answer);
        async {
            Err(IntegrationError::Invalid {
                text: "This plugin takes no commands".into(),
            })
        }
    }

    /// Runs once before the program ends; calls still in flight are dropped after it.
    fn shutdown(&self) -> impl Future<Output = ()> + Send;
}

/// Serves `input` until it ends or the core asks for a shutdown.
pub async fn serve_integration<I, R, W>(mut input: R, output: W, integration: I)
where
    I: Integration,
    R: AsyncBufRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let out = Output::new(Box::new(output), I::PROGRAM);
    let integration = Arc::new(integration);
    let mut tasks = JoinSet::new();

    let (status, mut statuses) = mpsc::unbounded_channel();
    let status = EventSender(status);
    tasks.spawn({
        let out = out.clone();
        async move {
            while let Some(event) = statuses.recv().await {
                let line: IntegrationLine = Line::Event(event);
                out.write(&line).await;
            }
        }
    });
    let (configure, mut configures) = mpsc::unbounded_channel::<(u64, Settings)>();
    tasks.spawn({
        let (out, integration) = (out.clone(), integration.clone());
        async move {
            while let Some((id, settings)) = configures.recv().await {
                let done = async { integration.configure(settings, status.clone()).await };
                answer::<I, _>(&out, id, done).await;
            }
        }
    });

    let mut stopped_by = None;
    let mut features = Vec::new();
    let mut line = Zeroizing::new(Vec::with_capacity(LINE_CAPACITY));
    loop {
        line.zeroize();
        match input.read_until(b'\n', &mut line).await {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => {
                eprintln!("{}: stdin could not be read; stopping", I::PROGRAM);
                break;
            }
        }
        while tasks.try_join_next().is_some() {}
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(IntegrationEnvelope { id, request }) = serde_json::from_slice(&line) else {
            // Never the line itself or serde's text, which quotes from it.
            eprintln!("{}: skipped a request that could not be read", I::PROGRAM);
            if let Ok(IdOnly { id }) = serde_json::from_slice(&line) {
                let text = UNREADABLE.into();
                reply(&out, id, Err(IntegrationError::Invalid { text })).await;
            }
            continue;
        };
        match request {
            IntegrationRequest::Hello { features: said, .. } => {
                features = said;
                reply(&out, id, to_value(I::manifest())).await;
            }
            IntegrationRequest::Configure {
                config,
                users,
                chats,
                open,
            } => {
                let settings = Settings {
                    config: config
                        .into_iter()
                        .map(|(name, value)| (name, Zeroizing::new(value)))
                        .collect(),
                    users,
                    chats,
                    open,
                    features: features.clone(),
                };
                let _ = configure.send((id, settings));
            }
            IntegrationRequest::Destinations => {
                let (out, integration) = (out.clone(), integration.clone());
                tasks.spawn(async move {
                    let places = async { integration.destinations().await };
                    answer::<I, _>(&out, id, places).await;
                });
            }
            IntegrationRequest::Deliver {
                destination,
                delivery,
                users,
                card,
            } => {
                let (out, integration) = (out.clone(), integration.clone());
                tasks.spawn(async move {
                    let sent = async {
                        integration
                            .deliver(destination, delivery, users, card)
                            .await
                    };
                    answer::<I, _>(&out, id, sent).await;
                });
            }
            IntegrationRequest::Respond {
                interaction,
                answer: said,
            } => {
                let (out, integration) = (out.clone(), integration.clone());
                tasks.spawn(async move {
                    let sent = async { integration.respond(interaction, said).await };
                    answer::<I, _>(&out, id, sent).await;
                });
            }
            IntegrationRequest::Shutdown => {
                stopped_by = Some(id);
                break;
            }
        }
    }
    line.zeroize();

    integration.shutdown().await;
    if let Some(id) = stopped_by {
        reply(&out, id, Ok(Value::Null)).await;
    }
    tasks.shutdown().await;
}

/// Answers request `id` with what `call` gives. A panic in it is answered as unknown, so the
/// core does not wait out its limit, and the plugin goes on. `call` must make the plugin's
/// future itself, as a method may panic before it returns one.
async fn answer<I: Integration, T: Serialize>(
    out: &Output,
    id: u64,
    call: impl Future<Output = Result<T, IntegrationError>>,
) {
    let result = match AssertUnwindSafe(call).catch_unwind().await {
        Ok(result) => result.and_then(to_value),
        Err(_) => {
            eprintln!("{}: a request failed inside the plugin", I::PROGRAM);
            Err(IntegrationError::Unknown {
                text: "The plugin failed while handling this".into(),
            })
        }
    };
    reply(out, id, result).await;
}

async fn reply(out: &Output, id: u64, result: Result<Value, IntegrationError>) {
    let outcome = match result {
        Ok(value) => Outcome::Ok(value),
        Err(error) => Outcome::Err(error),
    };
    let line: IntegrationLine = Line::Reply(IntegrationReply { id, outcome });
    out.write(&line).await;
}

fn to_value<T: Serialize>(value: T) -> Result<Value, IntegrationError> {
    serde_json::to_value(value).map_err(|_| IntegrationError::Invalid {
        text: "The plugin could not write its answer".into(),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::{Arc, Mutex};

    use mochi_plugin_protocol::integration::{
        Card, CardDelivery, ConnectionState, Destination, IntegrationError, IntegrationEvent,
        IntegrationKind, IntegrationManifest, IntegrationRequest, Scope,
    };
    use mochi_plugin_protocol::messages::{Line, Outcome};
    use serde_json::{json, Value};
    use tokio::sync::Semaphore;

    use super::*;
    use crate::test_support::IntegrationPipe;

    /// Records what it is asked. A config whose token is `slow`, and a delivery to `slow`, wait
    /// for `gate`.
    #[derive(Clone)]
    struct Recorder {
        log: Arc<Mutex<Vec<String>>>,
        gate: Arc<Semaphore>,
    }

    impl Recorder {
        fn start() -> (Recorder, IntegrationPipe) {
            let recorder = Recorder {
                log: Arc::default(),
                gate: Arc::new(Semaphore::new(0)),
            };
            let plugin = recorder.clone();
            let pipe =
                IntegrationPipe::start(|input, output| serve_integration(input, output, plugin));
            (recorder, pipe)
        }

        fn note(&self, text: String) {
            self.log.lock().unwrap().push(text);
        }

        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    impl Integration for Recorder {
        const PROGRAM: &'static str = "mochi-integration-test";

        fn manifest() -> IntegrationManifest {
            IntegrationManifest {
                kind: IntegrationKind::Integration,
                id: "recorder".into(),
                name: "Recorder".into(),
                version: "1.0.0".into(),
                protocol_version: 1,
                config_fields: Vec::new(),
                translations: BTreeMap::new(),
                domains: Vec::new(),
                scopes: BTreeSet::from([Scope::Notify]),
                executable_sha256: None,
                target: None,
            }
        }

        async fn configure(
            &self,
            settings: Settings,
            status: EventSender,
        ) -> Result<(), IntegrationError> {
            let token = settings.config["token"].to_string();
            self.note(format!("start {token}"));
            if token == "slow" {
                self.gate.acquire().await.unwrap().forget();
            }
            if token == "chatty" {
                let origin = Origin {
                    interaction: "i-1".into(),
                    user: "42".into(),
                    chat: "42".into(),
                    private: true,
                    sent_at_ms: 5,
                };
                status.command(origin.clone(), "status".into(), String::new());
                status.press(origin, "cancel:1".into());
            }
            if token == "refused" {
                status.status(ConnectionState::Refused, Some("bad token".into()));
            }
            self.note(format!("end {token}"));
            Ok(())
        }

        async fn destinations(&self) -> Result<Vec<Destination>, IntegrationError> {
            Ok(vec![Destination {
                id: "dm:1".into(),
                name: "Owner".into(),
                private: true,
                deliveries: BTreeSet::from([CardDelivery::Ping]),
            }])
        }

        async fn deliver(
            &self,
            destination: String,
            _delivery: CardDelivery,
            _users: Vec<String>,
            _card: Card,
        ) -> Result<(), IntegrationError> {
            match destination.as_str() {
                "slow" => self.gate.acquire().await.unwrap().forget(),
                "broken" => panic!("a bug in the plugin"),
                _ => {}
            }
            Ok(())
        }

        async fn respond(
            &self,
            interaction: String,
            answer: Answer,
        ) -> Result<(), IntegrationError> {
            self.note(format!("{interaction} {answer:?}"));
            Ok(())
        }

        async fn shutdown(&self) {
            self.note("shutdown".into());
        }
    }

    fn configure(token: &str) -> IntegrationRequest {
        IntegrationRequest::Configure {
            config: BTreeMap::from([("token".to_string(), token.to_string())]),
            users: Vec::new(),
            chats: Vec::new(),
            open: Vec::new(),
        }
    }

    fn deliver(destination: &str) -> IntegrationRequest {
        IntegrationRequest::Deliver {
            destination: destination.into(),
            delivery: CardDelivery::On,
            users: Vec::new(),
            card: Card {
                color: 0,
                mark: String::new(),
                title: "Hi".into(),
                fields: Vec::new(),
                note: None,
                at_ms: 0,
                buttons: Vec::new(),
            },
        }
    }

    #[tokio::test]
    async fn hello_and_destinations_are_answered() {
        let (_, mut pipe) = Recorder::start();
        let hello = IntegrationRequest::Hello {
            protocol_version: 1,
            features: Vec::new(),
        };
        assert_eq!(
            pipe.ok(1, hello).await,
            serde_json::to_value(Recorder::manifest()).unwrap()
        );
        assert_eq!(
            pipe.ok(2, IntegrationRequest::Destinations).await,
            json!([{ "id": "dm:1", "name": "Owner", "private": true, "deliveries": ["ping"] }])
        );
    }

    #[tokio::test]
    async fn a_second_configure_waits_for_the_first() {
        let (recorder, mut pipe) = Recorder::start();
        pipe.send(1, configure("slow")).await;
        pipe.send(2, configure("next")).await;
        // Answered, so both lines before it were read.
        pipe.ok(3, IntegrationRequest::Destinations).await;
        tokio::task::yield_now().await;
        assert_eq!(recorder.log(), ["start slow"]);
        recorder.gate.add_permits(1);
        assert_eq!(pipe.reply(1).await, Outcome::Ok(Value::Null));
        assert_eq!(pipe.reply(2).await, Outcome::Ok(Value::Null));
        assert_eq!(
            recorder.log(),
            ["start slow", "end slow", "start next", "end next"]
        );
    }

    #[tokio::test]
    async fn a_slow_delivery_does_not_hold_up_another() {
        let (recorder, mut pipe) = Recorder::start();
        pipe.send(1, deliver("slow")).await;
        assert_eq!(pipe.ok(2, deliver("fast")).await, Value::Null);
        recorder.gate.add_permits(1);
        assert_eq!(pipe.reply(1).await, Outcome::Ok(Value::Null));
    }

    #[tokio::test]
    async fn a_status_is_sent_as_an_event() {
        let (_, mut pipe) = Recorder::start();
        pipe.send(1, configure("refused")).await;
        let status = Line::Event(IntegrationEvent::Status {
            state: ConnectionState::Refused,
            reason: Some("bad token".into()),
        });
        // Before or after the answer.
        let lines = [
            pipe.next_line().await.unwrap(),
            pipe.next_line().await.unwrap(),
        ];
        assert!(lines.contains(&status), "{lines:?}");
    }

    #[tokio::test]
    async fn commands_and_presses_are_sent_in_order() {
        let (_, mut pipe) = Recorder::start();
        pipe.send(1, configure("chatty")).await;
        let mut events = Vec::new();
        while events.len() < 2 {
            if let Line::Event(event) = pipe.next_line().await.unwrap() {
                events.push(serde_json::to_value(event).unwrap());
            }
        }
        assert_eq!(events[0]["name"], "status");
        assert_eq!(events[0]["user"], "42");
        assert_eq!(events[1]["value"], "cancel:1");
    }

    #[tokio::test]
    async fn respond_reaches_the_integration() {
        let (recorder, mut pipe) = Recorder::start();
        let request = IntegrationRequest::Respond {
            interaction: "i-1".into(),
            answer: Answer::Denied,
        };
        assert_eq!(pipe.ok(1, request).await, Value::Null);
        assert_eq!(recorder.log(), ["i-1 Denied"]);
    }

    #[tokio::test]
    async fn a_panicking_delivery_is_answered_unknown() {
        let (_, mut pipe) = Recorder::start();
        let outcome = pipe.call(1, deliver("broken")).await;
        assert!(
            matches!(&outcome, Outcome::Err(IntegrationError::Unknown { .. })),
            "{outcome:?}"
        );
        pipe.ok(2, deliver("fast")).await;
    }

    /// A method may work before it returns its future; a bug there is answered too, and the
    /// next settings still get through.
    #[tokio::test]
    async fn a_panic_before_the_future_is_answered() {
        struct Eager;
        impl Integration for Eager {
            const PROGRAM: &'static str = "mochi-integration-test";

            fn manifest() -> IntegrationManifest {
                Recorder::manifest()
            }

            #[allow(clippy::manual_async_fn)]
            fn configure(
                &self,
                settings: Settings,
                _status: EventSender,
            ) -> impl Future<Output = Result<(), IntegrationError>> + Send {
                assert_ne!(settings.config["token"].as_str(), "broken");
                async { Ok(()) }
            }

            async fn destinations(&self) -> Result<Vec<Destination>, IntegrationError> {
                Ok(Vec::new())
            }

            async fn deliver(
                &self,
                _destination: String,
                _delivery: CardDelivery,
                _users: Vec<String>,
                _card: Card,
            ) -> Result<(), IntegrationError> {
                Ok(())
            }

            async fn shutdown(&self) {}
        }
        let mut pipe =
            IntegrationPipe::start(|input, output| serve_integration(input, output, Eager));
        let outcome = pipe.call(1, configure("broken")).await;
        assert!(
            matches!(&outcome, Outcome::Err(IntegrationError::Unknown { .. })),
            "{outcome:?}"
        );
        pipe.ok(2, configure("good")).await;
    }

    #[tokio::test]
    async fn shutdown_answers_then_ends() {
        let (recorder, mut pipe) = Recorder::start();
        // A delivery still waiting does not hold it up.
        pipe.send(1, deliver("slow")).await;
        assert_eq!(pipe.ok(2, IntegrationRequest::Shutdown).await, Value::Null);
        // The output ends although the input is still open.
        assert_eq!(pipe.next_line().await, None);
        assert_eq!(recorder.log(), ["shutdown"]);
    }

    #[tokio::test]
    async fn the_end_of_input_shuts_down() {
        let (recorder, pipe) = Recorder::start();
        pipe.finish().await;
        assert_eq!(recorder.log(), ["shutdown"]);
    }

    #[tokio::test]
    async fn an_unreadable_request_is_answered_without_echoing_it() {
        let (_, mut pipe) = Recorder::start();
        pipe.send_raw(
            r#"{"id":5,"method":"configure","params":{"config":{"token":"hunter2-secret"},"users":7}}"#,
        )
        .await;
        assert_eq!(
            pipe.reply(5).await,
            Outcome::Err(IntegrationError::Invalid {
                text: "The plugin could not read this request".into()
            })
        );
        pipe.send_raw("not json, hunter2-secret").await;
        pipe.ok(6, IntegrationRequest::Destinations).await;
        for line in pipe.finish().await {
            assert!(!line.contains("hunter2-secret"), "{line}");
        }
    }
}
