//! The smallest integration plugin: it "posts" a notification by writing the card's title to
//! stderr. It talks to no platform.
//!
//! In place of a chat it has a text file, whose path is one of its settings. Each line added to
//! it is a command from the first allowed person, such as `status` or `close Main BTCUSDT`, or
//! `press <value>` for a button. The answers are added to a file beside it, `<path>.answers`.
//!
//! `log-integration --manifest` prints the static manifest `scripts/plugin-package.mjs` packs.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mochi_plugin_protocol::integration::{
    Answer, Card, CardDelivery, ConfigField, ConnectionState, Destination, FieldKind,
    IntegrationError, IntegrationKind, IntegrationManifest, Origin, Scope,
    INTEGRATION_PROTOCOL_VERSION,
};
use mochi_plugin_sdk::integration::{serve_integration, EventSender, Integration, Settings};
use tokio::io::{stdin, stdout, AsyncWriteExt, BufReader};
use tokio::task::JoinHandle;

/// How often the command file is read.
const POLL: Duration = Duration::from_millis(300);

#[derive(Default)]
struct LogIntegration {
    chats: Mutex<Vec<String>>,
    /// Whether a notification's fields are logged too.
    details: AtomicBool,
    /// The files it was told to read, the current one last. An interaction begins with the place
    /// of its file here, so its answer goes beside that one whatever the settings are by then.
    files: Mutex<Vec<PathBuf>>,
    /// Reads the command file, until the next settings.
    reading: Mutex<Option<JoinHandle<()>>>,
}

impl Integration for LogIntegration {
    const PROGRAM: &'static str = "log-integration";

    fn manifest() -> IntegrationManifest {
        IntegrationManifest {
            kind: IntegrationKind::Integration,
            id: "log-example".into(),
            name: "Log example".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            protocol_version: INTEGRATION_PROTOCOL_VERSION,
            config_fields: vec![
                ConfigField {
                    name: "token".into(),
                    label: "Token".into(),
                    secret: true,
                    ..ConfigField::default()
                },
                ConfigField {
                    name: "commands".into(),
                    label: "File to read commands from".into(),
                    help: Some(
                        "Each line added to it is a command from the first person you allow."
                            .into(),
                    ),
                    optional: true,
                    ..ConfigField::default()
                },
                ConfigField {
                    name: "details".into(),
                    label: "Log the fields too".into(),
                    kind: FieldKind::Toggle,
                    default: Some("false".into()),
                    ..ConfigField::default()
                },
            ],
            translations: BTreeMap::from([(
                "zh-Hant".into(),
                BTreeMap::from([("Log the fields too".into(), "也記錄欄位".into())]),
            )]),
            domains: Vec::new(),
            scopes: BTreeSet::from([Scope::Notify, Scope::Read, Scope::ActConfirmed]),
            executable_sha256: None,
            target: None,
        }
    }

    async fn configure(
        &self,
        settings: Settings,
        events: EventSender,
    ) -> Result<(), IntegrationError> {
        // A real plugin connects to its platform with the token here, in a task of its own.
        let path = settings.config.get("commands").map(PathBuf::from);
        let reading = path
            .zip(settings.users.first().cloned())
            .map(|(path, user)| {
                let chat = settings.chats.first().unwrap_or(&user).clone();
                let mut files = self.files.lock().unwrap();
                files.push(path.clone());
                let file = files.len() - 1;
                tokio::spawn(read_commands(file, path, user, chat, events.clone()))
            });
        let before = std::mem::replace(&mut *self.reading.lock().unwrap(), reading);
        if let Some(before) = before {
            before.abort();
        }
        *self.chats.lock().unwrap() = settings.chats;
        let details = settings.config.get("details");
        let details = details.is_some_and(|value| value.as_str() == "true");
        self.details.store(details, Ordering::Relaxed);
        events.status(ConnectionState::Connected, None);
        Ok(())
    }

    /// One destination per allowed chat. A real plugin asks its platform for the chat's name.
    async fn destinations(&self) -> Result<Vec<Destination>, IntegrationError> {
        let chats = self.chats.lock().unwrap();
        Ok(chats
            .iter()
            .map(|id| Destination {
                id: id.clone(),
                name: format!("Log {id}"),
                private: false,
                deliveries: BTreeSet::from([CardDelivery::On, CardDelivery::Ping]),
            })
            .collect())
    }

    async fn deliver(
        &self,
        destination: String,
        _delivery: CardDelivery,
        users: Vec<String>,
        card: Card,
    ) -> Result<(), IntegrationError> {
        if !self.chats.lock().unwrap().contains(&destination) {
            return Err(IntegrationError::Invalid {
                text: "That chat is not allowed".into(),
            });
        }
        eprintln!("{destination}: {} (pings {})", card.title, users.len());
        if self.details.load(Ordering::Relaxed) {
            for field in &card.fields {
                eprintln!("  {}: {}", field.name, field.value);
            }
        }
        Ok(())
    }

    /// A real plugin posts this where the command was given, and shows nothing for `Denied`.
    async fn respond(&self, interaction: String, answer: Answer) -> Result<(), IntegrationError> {
        let Answer::Card { card, image } = answer else {
            return Ok(());
        };
        let mut lines = vec![format!("[{interaction}] {}", card.title)];
        for field in &card.fields {
            lines.push(format!("  {}: {}", field.name, field.value));
        }
        lines.extend(card.note.map(|note| format!("  {note}")));
        for button in &card.buttons {
            lines.push(format!("  ({}) press {}", button.label, button.value));
        }
        lines.extend(image.map(|image| format!("  an image, {} characters", image.len())));
        let file = interaction.split('-').next().and_then(|n| n.parse().ok());
        let path = file.and_then(|n: usize| self.files.lock().unwrap().get(n).cloned());
        let Some(path) = path else {
            return Ok(());
        };
        let mut name = path.into_os_string();
        name.push(".answers");
        let text = lines.join("\n") + "\n";
        append(name.into(), text)
            .await
            .map_err(|error| IntegrationError::Refused {
                text: error.to_string(),
            })
    }

    async fn shutdown(&self) {}
}

async fn append(path: PathBuf, text: String) -> std::io::Result<()> {
    let mut options = tokio::fs::OpenOptions::new();
    let mut file = options.create(true).append(true).open(path).await?;
    file.write_all(text.as_bytes()).await?;
    file.flush().await
}

/// The whole lines of the file at `path`: one still being written has no end yet.
async fn lines(path: &Path) -> std::io::Result<Vec<String>> {
    let text = tokio::fs::read_to_string(path).await?;
    let whole = text.rfind('\n').map_or("", |end| &text[..end]);
    Ok(whole.lines().map(str::to_string).collect())
}

/// Sends each line added to the file at `path` from now on.
async fn read_commands(
    file: usize,
    path: PathBuf,
    user: String,
    chat: String,
    events: EventSender,
) {
    // How many lines were read. `None`: what is there already is not known yet.
    let mut seen = None;
    loop {
        let all = match lines(&path).await {
            Ok(all) => all,
            // There is no file yet, so all of it will be new.
            Err(error) if seen.is_none() && error.kind() == ErrorKind::NotFound => Vec::new(),
            // Being saved or locked: what was read stays read.
            Err(_) => {
                tokio::time::sleep(POLL).await;
                continue;
            }
        };
        for line in all.iter().skip(seen.unwrap_or(all.len())) {
            // A real plugin passes on the platform's own id and time of the message.
            let now = SystemTime::now().duration_since(UNIX_EPOCH);
            let now = now.unwrap_or_default();
            let origin = Origin {
                interaction: format!("{file}-{}", now.as_nanos()),
                user: user.clone(),
                private: chat == user,
                chat: chat.clone(),
                sent_at_ms: now.as_millis() as i64,
            };
            let (name, args) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
            match name {
                "" => {}
                "press" => events.press(origin, args.into()),
                _ => events.command(origin, name.into(), args.into()),
            }
        }
        seen = Some(all.len());
        tokio::time::sleep(POLL).await;
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if std::env::args().nth(1).as_deref() == Some("--manifest") {
        let manifest = serde_json::to_string_pretty(&LogIntegration::manifest());
        println!("{}", manifest.expect("a manifest is plain JSON"));
        return;
    }
    serve_integration(BufReader::new(stdin()), stdout(), LogIntegration::default()).await;
}
