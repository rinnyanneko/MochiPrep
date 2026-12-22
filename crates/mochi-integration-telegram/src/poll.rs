//! Reading updates with `getUpdates`, one call held open at a time.
//!
//! The offset moves past an update only after it was handed on, so a crash reads it again; the
//! core's own checks make that harmless.

use std::sync::Arc;
use std::time::{Duration, Instant};

use mochi_plugin_sdk::feed::backoff;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::sleep;

use crate::api::{Api, Failure};

/// After this long without a failure, the next one waits the shortest time again.
const HEALTHY: Duration = Duration::from_secs(60);
/// How often to look again while another program reads the bot.
const CONFLICT_WAIT: Duration = Duration::from_secs(60);

/// What reading came to.
#[derive(Debug)]
pub enum Signal {
    /// Reading works, after a start or a failure.
    Ready,
    /// Reading failed; it is tried again.
    Lost,
    /// Another program reads this bot; looked at again every minute.
    Conflict,
    /// Reading ended for good.
    Refused(&'static str),
    /// A group became a supergroup.
    Migrated { from: String, to: String },
    /// A `message`, `callback_query` or `my_chat_member`, as Telegram sent it.
    Update(Value),
}

/// Reads until dropped, or until `out` is closed. Ends by itself only after [`Signal::Refused`].
pub async fn run(api: Arc<Api>, out: mpsc::Sender<Signal>) {
    let mut offset = 0;
    let mut tries = 0;
    let mut healthy_since = Instant::now();
    // What was said last, so a state that goes on is said once, and a change always is.
    let mut said: Option<Said> = None;
    loop {
        match api.updates(offset).await {
            Ok(updates) => {
                if said != Some(Said::Ready) {
                    healthy_since = Instant::now();
                }
                if !say(&out, &mut said, Said::Ready).await {
                    return;
                }
                for update in updates {
                    let Some(id) = update["update_id"].as_i64() else {
                        continue;
                    };
                    offset = offset.max(id + 1);
                    if let Some(signal) = read(update) {
                        if out.send(signal).await.is_err() {
                            return;
                        }
                    }
                }
            }
            Err(Failure::Unauthorized) => {
                let _ = out
                    .send(Signal::Refused("Telegram does not accept this bot token"))
                    .await;
                return;
            }
            Err(Failure::Conflict) => {
                if !say(&out, &mut said, Said::Conflict).await {
                    return;
                }
                sleep(CONFLICT_WAIT).await;
            }
            Err(_) => {
                if healthy_since.elapsed() >= HEALTHY {
                    tries = 0;
                }
                if !say(&out, &mut said, Said::Lost).await {
                    return;
                }
                sleep(backoff(tries)).await;
                tries = tries.saturating_add(1);
                healthy_since = Instant::now();
            }
        }
    }
}

/// The state `run` said last.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Said {
    Ready,
    Lost,
    Conflict,
}

/// Says `now` unless it was said last. False when nobody listens any more.
async fn say(out: &mpsc::Sender<Signal>, said: &mut Option<Said>, now: Said) -> bool {
    if said.replace(now) == Some(now) {
        return true;
    }
    let signal = match now {
        Said::Ready => Signal::Ready,
        Said::Lost => Signal::Lost,
        Said::Conflict => Signal::Conflict,
    };
    out.send(signal).await.is_ok()
}

/// What an update says, or `None` for one the plugin has no use for.
fn read(update: Value) -> Option<Signal> {
    let message = &update["message"];
    if message.is_object() {
        if let Some(to) = id(&message["migrate_to_chat_id"]) {
            let from = id(&message["chat"]["id"])?;
            return Some(Signal::Migrated { from, to });
        }
        return Some(Signal::Update(update));
    }
    let used = update["callback_query"].is_object() || update["my_chat_member"].is_object();
    used.then_some(Signal::Update(update))
}

fn id(value: &Value) -> Option<String> {
    value.as_i64().map(|id| id.to_string())
}
