//! An answer before it is a card: cut to what both platforms show in one message.

use mochi_plugin_protocol::integration::{Answer, Button, Card, CardField};

use crate::error::ApiError;
use crate::runtime::notify_message::truncate;

pub(super) const BLUE: u32 = 0x5b_8d_ef;
pub(super) const ORANGE: u32 = 0xf0_a0_4b;
pub(super) const RED: u32 = 0xe5_48_4d;

const TITLE_MAX: usize = 128;
const NAME_MAX: usize = 200;
const VALUE_MAX: usize = 1000;
const NOTE_MAX: usize = 2000;
const ROWS_MAX: usize = 20;
/// A Telegram message holds 4096 characters, a Discord embed 6000.
const TOTAL_MAX: usize = 3600;

pub(super) struct Reply {
    pub(super) color: u32,
    pub(super) mark: &'static str,
    pub(super) title: String,
    pub(super) fields: Vec<(String, String)>,
    pub(super) note: Option<String>,
    pub(super) buttons: Vec<Button>,
    /// A PNG, base64.
    pub(super) image: Option<String>,
    /// How it ended, for the operation log: nothing an exchange or a model said.
    pub(super) outcome: String,
}

impl Reply {
    pub(super) fn new(mark: &'static str, title: impl Into<String>) -> Reply {
        Reply {
            color: BLUE,
            mark,
            title: title.into(),
            fields: Vec::new(),
            note: None,
            buttons: Vec::new(),
            image: None,
            outcome: "done".into(),
        }
    }

    /// Nothing was done, for a reason of MochiPrep's own.
    pub(super) fn refused(text: impl Into<String>, outcome: &str) -> Reply {
        Reply {
            color: ORANGE,
            outcome: outcome.into(),
            ..Reply::new("⚠️", text)
        }
    }

    /// It was tried, or could not be.
    pub(super) fn failed(title: &str, error: &ApiError) -> Reply {
        let cause = error.log_cause().unwrap_or("");
        Reply {
            color: RED,
            note: Some(error.message().to_string()),
            outcome: format!("failed ({}) {cause}", error.status().as_u16())
                .trim_end()
                .to_string(),
            ..Reply::new("❌", title)
        }
    }

    pub(super) fn field(mut self, name: impl Into<String>, value: impl Into<String>) -> Reply {
        self.fields.push((name.into(), value.into()));
        self
    }

    pub(super) fn note(mut self, note: impl Into<String>) -> Reply {
        self.note = Some(note.into());
        self
    }

    /// As the plugin gets it, every text through `clean`. `more` says how many rows were left
    /// out, with `{}` for the number.
    pub(super) fn answer(self, clean: impl Fn(&str) -> String, more: &str, at_ms: i64) -> Answer {
        let title = truncate(&clean(&self.title), TITLE_MAX);
        let mut note = self
            .note
            .map(|note| truncate(clean(&note).trim(), NOTE_MAX))
            .filter(|note| !note.is_empty());
        let mut used = title.chars().count() + note.as_ref().map_or(0, |note| note.chars().count());
        let rows = self.fields.len();
        let mut fields = Vec::new();
        for (name, value) in self.fields {
            let name = truncate(&clean(&name), NAME_MAX);
            let value = truncate(&clean(&value), VALUE_MAX);
            used += name.chars().count() + value.chars().count();
            if fields.len() == ROWS_MAX || (used > TOTAL_MAX && !fields.is_empty()) {
                break;
            }
            // Discord refuses a message with an empty field.
            let value = if value.trim().is_empty() {
                "—".into()
            } else {
                value
            };
            fields.push(CardField { name, value });
        }
        if fields.len() < rows {
            let more = more.replace("{}", &(rows - fields.len()).to_string());
            note = Some(match note {
                Some(note) => format!("{more}\n{note}"),
                None => more,
            });
        }
        Answer::Card {
            card: Card {
                color: self.color,
                mark: self.mark.into(),
                title,
                fields,
                note,
                at_ms,
                buttons: self.buttons,
            },
            image: self.image,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(reply: Reply) -> Card {
        let answer = reply.answer(|text| text.replace("hunter2", "***"), "{} more", 0);
        let Answer::Card { card, .. } = answer else {
            panic!("not a card")
        };
        card
    }

    #[test]
    fn a_long_list_is_cut_with_a_count() {
        let mut reply = Reply::new("", "List").note("Why");
        for n in 0..25 {
            reply = reply.field(n.to_string(), "x");
        }
        let card = card(reply);
        assert_eq!(card.fields.len(), 20);
        assert_eq!(card.note.as_deref(), Some("5 more\nWhy"));
    }

    #[test]
    fn a_card_fits_in_one_message() {
        let mut reply = Reply::new("", "List");
        for n in 0..10 {
            reply = reply.field(n.to_string(), "x".repeat(900));
        }
        let card = card(reply);
        assert_eq!(card.fields.len(), 3);
        assert_eq!(card.note.as_deref(), Some("7 more"));
    }

    #[test]
    fn every_text_is_cleaned() {
        let reply = Reply::new("", "a hunter2")
            .field("b hunter2", "c hunter2")
            .note("d hunter2");
        let text = format!("{:?}", card(reply));
        assert!(!text.contains("hunter2"), "{text}");
    }
}
