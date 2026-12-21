//! What Discord says when someone gives a command or presses a button, and the texts the plugin
//! itself says back: to people and in places the owner did not allow.

use std::collections::HashMap;

use mochi_plugin_protocol::integration::Origin;
use serde_json::{json, Value};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use crate::commands;

/// The first moment of Discord's ids, in Unix milliseconds.
const EPOCH_MS: i64 = 1_420_070_400_000;
/// Shown only to the person who asked.
pub const ONLY_YOU: u64 = 64;

#[derive(Debug, PartialEq, Eq)]
pub enum Asked {
    Command {
        name: String,
        args: String,
    },
    Press {
        value: String,
    },
    /// Someone is typing in `option` of `name`.
    Suggest {
        name: String,
        option: String,
        typed: String,
    },
}

pub struct Interaction {
    /// What authorises its answers, for 15 minutes.
    pub token: Zeroizing<String>,
    pub origin: Origin,
    pub asked: Asked,
    /// The language the person uses Discord in.
    pub locale: String,
}

/// An interaction the plugin can relay, and `None` for anything else Discord sends. A chart that
/// names no timeframe gets `timeframe`.
pub fn read(raw: &Value, timeframe: &str) -> Option<Interaction> {
    let id = raw["id"].as_str()?;
    let number: u64 = id.parse().ok()?;
    let data = &raw["data"];
    let asked = match raw["type"].as_u64()? {
        2 if data["type"] == 1 => {
            let (name, args) = commands::args(data, timeframe)?;
            Asked::Command { name, args }
        }
        3 if data["component_type"] == 2 => Asked::Press {
            value: data["custom_id"].as_str()?.to_string(),
        },
        4 if data["type"] == 1 => {
            let (name, option, typed) = commands::focused(data)?;
            Asked::Suggest {
                name,
                option,
                typed,
            }
        }
        _ => return None,
    };
    let guild = raw.get("guild_id").is_some_and(|guild| !guild.is_null());
    let person = if guild {
        &raw["member"]["user"]
    } else {
        &raw["user"]
    };
    Some(Interaction {
        token: Zeroizing::new(raw["token"].as_str()?.to_string()),
        origin: Origin {
            interaction: id.to_string(),
            user: person["id"].as_str()?.to_string(),
            chat: raw["channel_id"].as_str()?.to_string(),
            // 1 is the private chat with the bot, as opposed to one among people.
            private: !guild && raw["context"] == 1,
            // From the id, so a clock that is wrong on this computer does not matter here.
            sent_at_ms: i64::try_from(number >> 22).ok()? + EPOCH_MS,
        },
        asked,
        locale: raw["locale"].as_str().unwrap_or_default().to_string(),
    })
}

/// Discord's answer to someone typing: what they may choose.
pub fn choices(choices: &[mochi_plugin_protocol::integration::Choice]) -> Value {
    let choices: Vec<Value> = choices
        .iter()
        .map(|choice| json!({ "name": choice.name, "value": choice.value }))
        .collect();
    json!({ "type": 8, "data": { "choices": choices } })
}

/// Says "thinking…" until the answer comes.
pub fn thinking(only_you: bool) -> Value {
    let flags = if only_you { ONLY_YOU } else { 0 };
    json!({ "type": 5, "data": { "flags": flags } })
}

/// Answers at once with `text`, shown only to the person who asked.
pub fn only_you(text: &str) -> Value {
    json!({ "type": 4, "data": private_text(text) })
}

pub fn private_text(text: &str) -> Value {
    json!({ "content": text, "flags": ONLY_YOU, "allowed_mentions": { "parse": [] } })
}

pub fn not_available(locale: &str) -> &'static str {
    match locale {
        "zh-TW" => "無法使用",
        "zh-CN" => "无法使用",
        "ja" => "利用できません",
        _ => "Not available",
    }
}

/// For someone on the list, so the owner can add the channel.
pub fn channel_not_listed(locale: &str, channel: &str) -> String {
    match locale {
        "zh-TW" => format!("這個頻道不在 MochiPrep 的名單上。它的 ID 是 {channel}。"),
        "zh-CN" => format!("这个频道不在 MochiPrep 的名单上。它的 ID 是 {channel}。"),
        "ja" => format!(
            "このチャンネルは MochiPrep のリストにありません。チャンネル ID は {channel} です。"
        ),
        _ => format!("This channel is not on MochiPrep's list. Its id is {channel}."),
    }
}

/// An interaction waiting for its answer.
pub struct Waiting {
    pub token: Zeroizing<String>,
    pub locale: String,
    /// The interaction's id, for suggestions: their answer is its first and only callback.
    pub suggest: Option<String>,
    /// Dropped with this, which ends the wait for it to run out.
    pub answered: oneshot::Sender<()>,
}

/// The interactions waiting for an answer, by id.
#[derive(Default)]
pub struct Open(HashMap<String, Waiting>);

impl Open {
    pub fn add(&mut self, id: String, waiting: Waiting) {
        self.0.insert(id, waiting);
    }

    /// Each is answered once, so it is put back only when its answer was refused.
    pub fn take(&mut self, id: &str) -> Option<Waiting> {
        self.0.remove(id)
    }

    /// Waits on, or returns it when its time is over and nobody would clean it up.
    pub fn put_back(&mut self, id: String, waiting: Waiting) -> Option<Waiting> {
        if waiting.answered.is_closed() {
            return Some(waiting);
        }
        self.add(id, waiting);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command() -> Value {
        json!({
            "id": "175928847299117063",
            "type": 2,
            "token": "secret",
            "channel_id": "500",
            "guild_id": "1",
            "context": 0,
            "locale": "ja",
            "member": { "user": { "id": "42" } },
            "data": { "type": 1, "name": "agent", "options": [{ "name": "agent", "value": "momo" }] }
        })
    }

    #[test]
    fn it_says_who_where_and_when() {
        let read = read(&command(), "1h").unwrap();
        assert_eq!(
            read.origin,
            Origin {
                interaction: "175928847299117063".into(),
                user: "42".into(),
                chat: "500".into(),
                private: false,
                // Discord's own example of an id.
                sent_at_ms: 1_462_015_105_796,
            }
        );
        let (name, args) = ("agent".into(), "momo".into());
        assert_eq!(read.asked, Asked::Command { name, args });
        assert_eq!(read.locale, "ja");
    }

    #[test]
    fn only_a_chat_with_the_bot_is_private() {
        let mut raw = command();
        let fields = raw.as_object_mut().unwrap();
        fields.remove("guild_id");
        fields.remove("member");
        raw["user"] = json!({ "id": "42" });
        for (context, private) in [
            (json!(1), true),
            (json!(2), false),
            (json!(0), false),
            (Value::Null, false),
        ] {
            raw["context"] = context;
            assert_eq!(read(&raw, "1h").unwrap().origin.private, private);
        }
        let mut raw = command();
        raw["context"] = json!(1);
        assert!(!read(&raw, "1h").unwrap().origin.private);
    }

    #[test]
    fn an_odd_interaction_is_not_read() {
        let change = |at: &str, value: Value| {
            let mut raw = command();
            *raw.pointer_mut(at).unwrap() = value;
            raw
        };
        for odd in [
            change("/member", json!({})),
            change("/id", json!("not-a-number")),
            change("/id", json!(7)),
            change("/token", Value::Null),
            change("/channel_id", Value::Null),
            // A ping, a press of a list, a question for suggestions, a form.
            change("/type", json!(1)),
            change("/type", json!(3)),
            change("/type", json!(4)),
            change("/type", json!(5)),
            // A command in a person's or a message's menu.
            change("/data/type", json!(2)),
            change("/data/name", json!("arm")),
            json!({}),
            json!([]),
        ] {
            assert!(read(&odd, "1h").is_none(), "{odd}");
        }
    }
}
