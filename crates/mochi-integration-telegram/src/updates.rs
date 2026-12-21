//! What an update from Telegram asks: a command, as the protocol carries it.

use mochi_plugin_protocol::integration::Origin;
use serde_json::Value;

use crate::api::Me;
use crate::commands;

#[derive(Debug, PartialEq, Eq)]
pub enum Asked {
    Command { name: String, args: String },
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

/// An update → what was asked, if it is a command.
pub fn read(update: &Value, me: &Me, _now_ms: i64) -> Option<Incoming> {
    let number = update["update_id"].as_i64()?;
    let message = &update["message"];
    let text = message["text"].as_str()?;
    let (name, args) = commands::read(text, &me.username)?;
    let sender = sender(update)?;
    let seconds = message["date"].as_i64()?;
    Some(Incoming {
        origin: Origin {
            // The same update read twice is the same interaction, which is answered once.
            interaction: format!("{}:{number}", me.id),
            user: sender.id,
            chat: message["chat"]["id"].as_i64()?.to_string(),
            private: sender.private,
            sent_at_ms: seconds.checked_mul(1000)?,
        },
        asked: Asked::Command { name, args },
        reply_to: message["message_id"].as_i64(),
    })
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
