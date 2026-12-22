//! What an update from Telegram asks: a command or a button press, as the protocol carries it.

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use mochi_plugin_protocol::integration::Origin;
use serde_json::Value;
use tokio::time::Instant;

use crate::api::Me;
use crate::commands;

#[derive(Debug, PartialEq, Eq)]
pub enum Asked {
    Command {
        name: String,
        args: String,
    },
    /// `id` is the press's own, which stops the button's spinner.
    Press {
        value: String,
        id: String,
    },
}

#[derive(Debug)]
pub struct Incoming {
    pub origin: Origin,
    pub asked: Asked,
    /// The message to answer under.
    pub reply_to: Option<i64>,
}

/// Who wrote a message, and whether in a private chat.
pub struct Sender {
    pub id: String,
    pub name: String,
    pub private: bool,
}

/// An update → what was asked, if it is a command or a press. `now_ms` is when a press was
/// read: Telegram does not say when it was made.
pub fn read(update: &Value, me: &Me, now_ms: i64) -> Option<Incoming> {
    let number = update["update_id"].as_i64()?;
    // The same update read twice is the same interaction, which is answered once.
    let interaction = format!("{}:{number}", me.id);
    let press = &update["callback_query"];
    if press.is_object() {
        let message = &press["message"];
        let chat = &message["chat"];
        let from = &press["from"];
        // Anyone who follows a channel could press: its posts get no buttons, and a press on
        // an old one is not read.
        if chat["type"] == "channel" {
            return None;
        }
        return Some(Incoming {
            origin: Origin {
                interaction,
                user: from["id"].as_i64()?.to_string(),
                chat: chat["id"].as_i64()?.to_string(),
                private: chat["type"] == "private",
                sent_at_ms: now_ms,
            },
            asked: Asked::Press {
                value: press["data"].as_str()?.to_string(),
                id: press["id"].as_str()?.to_string(),
            },
            reply_to: message["message_id"].as_i64(),
        });
    }
    let message = &update["message"];
    let text = message["text"].as_str()?;
    let (name, args) = commands::read(text, &me.username)?;
    let sender = sender(update)?;
    let seconds = message["date"].as_i64()?;
    Some(Incoming {
        origin: Origin {
            interaction,
            user: sender.id,
            chat: message["chat"]["id"].as_i64()?.to_string(),
            private: sender.private,
            sent_at_ms: seconds.checked_mul(1000)?,
        },
        asked: Asked::Command { name, args },
        reply_to: message["message_id"].as_i64(),
    })
}

/// Who made the bot an admin of a channel, and the channel, when the update says so.
pub fn added_to_channel(update: &Value) -> Option<(String, String)> {
    let changed = &update["my_chat_member"];
    let chat = &changed["chat"];
    let admin = changed["new_chat_member"]["status"] == "administrator";
    if chat["type"] != "channel" || !admin || changed["from"]["is_bot"] == true {
        return None;
    }
    let user = changed["from"]["id"].as_i64()?.to_string();
    Some((user, chat["id"].as_i64()?.to_string()))
}

/// The person who wrote a message.
pub fn sender(update: &Value) -> Option<Sender> {
    let message = &update["message"];
    let from = &message["from"];
    if from["is_bot"] == true {
        return None;
    }
    let first = from["first_name"].as_str().unwrap_or_default();
    let name = match from["last_name"].as_str() {
        Some(last) => format!("{first} {last}"),
        None => first.to_string(),
    };
    Some(Sender {
        id: from["id"].as_i64()?.to_string(),
        name,
        private: message["chat"]["type"] == "private",
    })
}

/// How long an answer is waited for, and how many at once.
const KEEP: Duration = Duration::from_secs(15 * 60);
const OPEN_MAX: usize = 1000;

/// Where an answer goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    pub chat: String,
    pub reply_to: Option<i64>,
}

/// Answers waiting: each for 15 minutes, at most 1000, the oldest given up first.
#[derive(Default)]
pub struct Open {
    waiting: BTreeMap<String, (Waiting, Instant)>,
    order: VecDeque<String>,
}

impl Open {
    pub fn add(&mut self, interaction: String, waiting: Waiting, now: Instant) {
        self.forget(now);
        if self.waiting.contains_key(&interaction) {
            return;
        }
        while self.order.len() >= OPEN_MAX {
            if let Some(oldest) = self.order.pop_front() {
                self.waiting.remove(&oldest);
            }
        }
        self.order.push_back(interaction.clone());
        self.waiting.insert(interaction, (waiting, now));
    }

    /// Where the answer to `interaction` goes, once.
    pub fn take(&mut self, interaction: &str, now: Instant) -> Option<Waiting> {
        self.forget(now);
        let (waiting, _) = self.waiting.remove(interaction)?;
        self.order.retain(|known| known != interaction);
        Some(waiting)
    }

    fn forget(&mut self, now: Instant) {
        while let Some(oldest) = self.order.front() {
            let old = self
                .waiting
                .get(oldest)
                .is_none_or(|(_, at)| now.saturating_duration_since(*at) >= KEEP);
            if !old {
                break;
            }
            if let Some(oldest) = self.order.pop_front() {
                self.waiting.remove(&oldest);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(chat: &str) -> Waiting {
        Waiting {
            chat: chat.into(),
            reply_to: Some(1),
        }
    }

    #[test]
    fn an_answer_is_taken_once_and_not_after_its_time() {
        let start = Instant::now();
        let mut open = Open::default();
        open.add("a".into(), waiting("1"), start);
        open.add("b".into(), waiting("2"), start + Duration::from_secs(60));
        assert_eq!(open.take("a", start), Some(waiting("1")));
        assert_eq!(open.take("a", start), None);
        assert_eq!(open.take("b", start + KEEP + Duration::from_secs(60)), None);
    }

    #[test]
    fn the_oldest_is_given_up_first() {
        let now = Instant::now();
        let mut open = Open::default();
        for n in 0..=OPEN_MAX {
            open.add(n.to_string(), waiting("1"), now);
        }
        assert_eq!(open.take("0", now), None);
        assert!(open.take("1", now).is_some());
        assert!(open.take(&OPEN_MAX.to_string(), now).is_some());
    }
}
