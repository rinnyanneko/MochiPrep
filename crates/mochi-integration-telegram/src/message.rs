//! A card as Telegram shows it: plain text with bold ranges and mentions given as entities, so
//! nothing is markup and cutting a long card cannot break any.

use mochi_plugin_protocol::integration::Card;
use serde_json::{json, Value};

/// The longest message text, and the longest photo caption, in UTF-16 units.
pub const TEXT_MAX: usize = 4096;
pub const CAPTION_MAX: usize = 1024;
/// Buttons in a row.
const ROW: usize = 2;
const CUT: char = '…';

/// Who a card calls for.
#[derive(Clone, Copy)]
pub enum Ping<'a> {
    None,
    /// By user id and name.
    Users(&'a [(String, String)]),
}

enum Style {
    Plain,
    Bold,
    Link(String),
}

/// The text and entities of a card; `max` is [`TEXT_MAX`], or [`CAPTION_MAX`] for a caption.
pub fn text(card: &Card, ping: Ping<'_>, max: usize) -> (String, Vec<Value>) {
    let mut pieces: Vec<(String, Style)> = Vec::new();
    if let Ping::Users(people) = ping {
        for (at, (id, name)) in people.iter().enumerate() {
            if at > 0 {
                pieces.push((" ".into(), Style::Plain));
            }
            let name = if name.trim().is_empty() { id } else { name };
            pieces.push((name.clone(), Style::Link(format!("tg://user?id={id}"))));
        }
        if !people.is_empty() {
            pieces.push(("\n".into(), Style::Plain));
        }
    }
    pieces.push((format!("{} {}", card.mark, card.title), Style::Bold));
    for field in &card.fields {
        pieces.push((format!("\n{}: ", field.name), Style::Plain));
        pieces.push((field.value.clone(), Style::Bold));
    }
    if let Some(note) = &card.note {
        pieces.push((format!("\n{note}"), Style::Plain));
    }
    let whole: usize = pieces.iter().map(|(piece, _)| units(piece)).sum();
    // Cut field by field, then character by character, leaving room for the mark of the cut.
    let room = if whole > max {
        max - CUT.len_utf16()
    } else {
        max
    };
    let mut text = String::new();
    let mut used = 0;
    let mut entities = Vec::new();
    for (piece, style) in pieces {
        let start = used;
        let mut cut = false;
        for c in piece.chars() {
            if used + c.len_utf16() > room {
                cut = true;
                break;
            }
            text.push(c);
            used += c.len_utf16();
        }
        // Built after the cut, so none can point past the end.
        let length = used - start;
        if length > 0 {
            match style {
                Style::Plain => {}
                Style::Bold => {
                    entities.push(json!({ "type": "bold", "offset": start, "length": length }))
                }
                Style::Link(url) => entities.push(
                    json!({ "type": "text_link", "offset": start, "length": length, "url": url }),
                ),
            }
        }
        if cut {
            break;
        }
    }
    if whole > max {
        text.push(CUT);
    }
    (text, entities)
}

/// The `reply_markup` for a card's buttons, in rows of two; `None` without buttons.
pub fn keyboard(card: &Card) -> Option<Value> {
    if card.buttons.is_empty() {
        return None;
    }
    let rows: Vec<Value> = card
        .buttons
        .chunks(ROW)
        .map(|row| {
            row.iter()
                .map(|button| json!({ "text": button.label, "callback_data": button.value }))
                .collect()
        })
        .collect();
    Some(json!({ "inline_keyboard": rows }))
}

/// A length as Telegram counts it.
pub fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mochi_plugin_protocol::integration::{Button, CardField};

    fn card() -> Card {
        Card {
            color: 0,
            mark: "🟢".into(),
            title: "Filled".into(),
            fields: vec![
                CardField {
                    name: "Price".into(),
                    value: "70,000".into(),
                },
                CardField {
                    name: "Size".into(),
                    value: "0.01".into(),
                },
            ],
            note: Some("From chat".into()),
            at_ms: 0,
            buttons: Vec::new(),
        }
    }

    fn units(text: &str) -> usize {
        text.encode_utf16().count()
    }

    fn bold(at: usize, length: usize) -> Value {
        json!({ "type": "bold", "offset": at, "length": length })
    }

    #[test]
    fn a_card_is_text_with_bold_ranges() {
        let (text, entities) = text(&card(), Ping::None, 4096);
        assert_eq!(text, "🟢 Filled\nPrice: 70,000\nSize: 0.01\nFrom chat");
        // "🟢" is two UTF-16 units.
        assert_eq!(entities, [bold(0, 9), bold(17, 6), bold(30, 4)]);
    }

    #[test]
    fn a_long_card_still_fits() {
        let mut long = card();
        long.fields = (0..20)
            .map(|at| CardField {
                name: format!("F{at}"),
                value: "😀".repeat(1000),
            })
            .collect();
        long.note = Some("x".repeat(2000));
        for max in [4096, 1024] {
            let (text, entities) = text(&long, Ping::None, max);
            assert!(units(&text) <= max, "{max}: {}", units(&text));
            assert!(text.ends_with('…'));
            for entity in &entities {
                let end = entity["offset"].as_u64().unwrap() + entity["length"].as_u64().unwrap();
                assert!(end as usize <= units(&text), "{entity}");
                assert!(entity["length"].as_u64().unwrap() > 0);
            }
            // Never half of a character.
            assert!(!text.contains('\u{FFFD}'));
        }
    }

    #[test]
    fn card_text_is_never_markup() {
        let mut odd = card();
        odd.title = "<b>&amp;</b> *_`".into();
        let (text, _) = text(&odd, Ping::None, 4096);
        assert!(text.starts_with("🟢 <b>&amp;</b> *_`\n"), "{text}");
        let keyboard = keyboard(&Card {
            buttons: vec![Button {
                label: "<i>".into(),
                value: "x".into(),
            }],
            ..odd
        });
        assert!(!keyboard.unwrap().to_string().contains("parse_mode"));
    }

    #[test]
    fn only_a_ping_mentions() {
        let (_, entities) = text(&card(), Ping::None, 4096);
        assert!(entities.iter().all(|e| e["type"] == "bold"));
        let people = [("42".to_string(), "Ann".to_string())];
        let (text, entities) = text(&card(), Ping::Users(&people), 4096);
        assert!(text.starts_with("Ann\n🟢 Filled"), "{text}");
        assert_eq!(
            entities[0],
            json!({ "type": "text_link", "offset": 0, "length": 3, "url": "tg://user?id=42" })
        );
        assert_eq!(entities[1], bold(4, 9));
    }

    #[test]
    fn buttons_keep_their_value() {
        assert_eq!(keyboard(&card()), None);
        let mut pressed = card();
        pressed.buttons = ["a", "b", "c"]
            .map(|value| Button {
                label: value.to_uppercase(),
                value: format!("confirm:{value}"),
            })
            .into();
        let keyboard = keyboard(&pressed).unwrap();
        let rows = keyboard["inline_keyboard"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].as_array().unwrap().len(), 2);
        assert_eq!(
            rows[1][0],
            json!({ "text": "C", "callback_data": "confirm:c" })
        );
    }
}
