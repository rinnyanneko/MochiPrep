//! A card as a Discord message.

use mochi_domain::time::iso_string;
use mochi_plugin_protocol::integration::{Button, Card};
use serde_json::{json, Value};

/// Discord's limits, in UTF-16 units. It refuses the whole message past any of them.
const TITLE_MAX: usize = 256;
const NAME_MAX: usize = 256;
const VALUE_MAX: usize = 1024;
const NOTE_MAX: usize = 4096;
const EMBED_MAX: usize = 6000;
const FIELDS_MAX: usize = 25;
const LABEL_MAX: usize = 80;
const ROW: usize = 5;
const ROWS_MAX: usize = 5;

const FOOTER: &str = "MochiPrep";
/// The name a chart is attached under.
pub const IMAGE_NAME: &str = "chart.png";

/// Whom a message mentions. Nothing in a card can.
pub enum Ping<'a> {
    None,
    Users(&'a [String]),
}

/// The JSON body of a message showing `card`, with room for a chart when `image`.
pub fn body(card: &Card, ping: Ping<'_>, image: bool) -> Value {
    let title = escaped(&card.title, TITLE_MAX);
    let note = card.note.as_deref().filter(|note| !note.trim().is_empty());
    let note = note.map(|note| escaped(note, NOTE_MAX));
    let mut left = EMBED_MAX - units(FOOTER) - units(&title) - note.as_deref().map_or(0, units);

    let mut fields = Vec::new();
    // Discord refuses an embed with an empty field.
    let filled = card
        .fields
        .iter()
        .filter(|f| !f.value.trim().is_empty() && !f.name.trim().is_empty());
    for field in filled.take(FIELDS_MAX) {
        let (name, value) = (
            escaped(&field.name, NAME_MAX),
            escaped(&field.value, VALUE_MAX),
        );
        let Some(rest) = left.checked_sub(units(&name) + units(&value)) else {
            break;
        };
        left = rest;
        fields.push(json!({ "name": name, "value": value, "inline": true }));
    }

    let mut embed = json!({
        "color": card.color & 0xff_ff_ff,
        "title": title,
        "fields": fields,
        "footer": { "text": FOOTER },
        // Discord shows it in each reader's own time zone.
        "timestamp": iso_string(card.at_ms),
    });
    if let Some(note) = note {
        embed["description"] = note.into();
    }
    if image {
        embed["image"] = json!({ "url": format!("attachment://{IMAGE_NAME}") });
    }
    let mut body = json!({ "embeds": [embed], "allowed_mentions": { "parse": [] } });
    if let Ping::Users(users) = ping {
        let mentions: Vec<String> = users.iter().map(|user| format!("<@{user}>")).collect();
        body["content"] = mentions.join(" ").into();
        body["allowed_mentions"]["users"] = json!(users);
    }
    if image {
        body["attachments"] = json!([{ "id": 0, "filename": IMAGE_NAME }]);
    }
    if !card.buttons.is_empty() {
        let rows = card.buttons.chunks(ROW).take(ROWS_MAX);
        body["components"] = rows
            .map(|row| json!({ "type": 1, "components": row.iter().map(button).collect::<Vec<_>>() }))
            .collect();
    }
    body
}

fn button(button: &Button) -> Value {
    // A label is not markdown, so it is cut and not escaped.
    let label = fitted(button.label.chars().map(|c| (None, c)), LABEL_MAX);
    json!({ "type": 2, "style": 2, "label": label, "custom_id": button.value })
}

/// Length as Discord counts it.
fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `text` shown as it is typed: a name like `grid_bot_1` keeps its underscores and a link stays
/// text. At most `max` units long, without cutting an escape in half.
fn escaped(text: &str, max: usize) -> String {
    let special = |c: char| {
        matches!(
            c,
            '\\' | '*' | '_' | '~' | '`' | '|' | '[' | ']' | '<' | '>' | '#'
        )
    };
    fitted(text.chars().map(|c| (special(c).then_some('\\'), c)), max)
}

/// Joins the characters, each with its escape if it has one, and ends in "…" when they are more
/// than `max` units.
fn fitted(chars: impl Iterator<Item = (Option<char>, char)>, max: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    // How much of `out` leaves room for the "…".
    let mut cut = 0;
    for (escape, c) in chars {
        used += c.len_utf16() + escape.map_or(0, char::len_utf16);
        if used > max {
            out.truncate(cut);
            out.push('…');
            break;
        }
        out.extend(escape);
        out.push(c);
        if used < max {
            cut = out.len();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use mochi_plugin_protocol::integration::CardField;

    use super::*;

    fn card() -> Card {
        Card {
            color: 0x5b_8d_ef,
            mark: "🔵".into(),
            title: "Position opened".into(),
            fields: vec![CardField {
                name: "Agent".into(),
                value: "grid_1".into(),
            }],
            note: Some("Why [this](x)".into()),
            at_ms: 1_700_000_000_000,
            buttons: Vec::new(),
        }
    }

    fn pressable(count: usize) -> Vec<Button> {
        (0..count)
            .map(|n| Button {
                label: format!("Do {n}"),
                value: format!("execute:{n}"),
            })
            .collect()
    }

    #[test]
    fn a_card_is_an_embed() {
        let body = body(&card(), Ping::None, false);
        assert_eq!(
            body,
            json!({
                "embeds": [{
                    "color": 0x5b_8d_ef,
                    "title": "Position opened",
                    "fields": [{ "name": "Agent", "value": "grid\\_1", "inline": true }],
                    "footer": { "text": "MochiPrep" },
                    "timestamp": "2023-11-14T22:13:20.000Z",
                    "description": "Why \\[this\\](x)"
                }],
                "allowed_mentions": { "parse": [] }
            })
        );
    }

    /// Whether `text` ends in the escape of a character that was cut off.
    fn half_an_escape(text: &str) -> bool {
        let text = text.trim_end_matches('…');
        let slashes = text.len() - text.trim_end_matches('\\').len();
        slashes % 2 == 1
    }

    #[test]
    fn an_escaped_card_still_fits() {
        for mark in ["*", "\\", "x*", "**x"] {
            let long = Card {
                title: "_".repeat(300),
                fields: (0..30)
                    .map(|n| CardField {
                        name: format!("{n}{}", "~".repeat(400)),
                        value: mark.repeat(1000),
                    })
                    .collect(),
                note: Some("`".repeat(2000)),
                ..card()
            };
            for note in [long.note.clone(), None] {
                let body = body(
                    &Card {
                        note,
                        ..long.clone()
                    },
                    Ping::None,
                    false,
                );
                let embed = &body["embeds"][0];
                let mut total = units(FOOTER);
                let mut check = |text: &Value, max: usize| {
                    let text = text.as_str().unwrap();
                    assert!(!text.is_empty() && units(text) <= max, "{}", units(text));
                    assert!(!half_an_escape(text), "{text}");
                    total += units(text);
                };
                check(&embed["title"], TITLE_MAX);
                if let Some(note) = embed.get("description") {
                    check(note, NOTE_MAX);
                }
                let fields = embed["fields"].as_array().unwrap();
                assert!(!fields.is_empty() && fields.len() <= FIELDS_MAX);
                for field in fields {
                    check(&field["name"], NAME_MAX);
                    check(&field["value"], VALUE_MAX);
                }
                assert!(total <= EMBED_MAX, "{total}");
            }
        }
    }

    #[test]
    fn a_text_of_exactly_the_limit_is_not_cut() {
        assert_eq!(escaped(&"a".repeat(256), 256), "a".repeat(256));
        assert_eq!(escaped(&"a".repeat(257), 256), "a".repeat(255) + "…");
    }

    #[test]
    fn emoji_count_twice() {
        assert_eq!(escaped(&"😀".repeat(128), 256), "😀".repeat(128));
        assert_eq!(escaped(&"😀".repeat(129), 256), "😀".repeat(127) + "…");
    }

    #[test]
    fn an_empty_field_is_left_out() {
        let mut card = card();
        card.fields[0].value = " ".into();
        assert_eq!(
            body(&card, Ping::None, false)["embeds"][0]["fields"],
            json!([])
        );
    }

    #[test]
    fn only_a_ping_mentions() {
        let mut card = card();
        card.title = "@everyone <@1>".into();
        let silent = body(&card, Ping::None, false);
        assert_eq!(silent["allowed_mentions"], json!({ "parse": [] }));
        assert!(silent.get("content").is_none());
        let loud = body(&card, Ping::Users(&["42".into(), "43".into()]), false);
        assert_eq!(loud["content"], "<@42> <@43>");
        assert_eq!(
            loud["allowed_mentions"],
            json!({ "parse": [], "users": ["42", "43"] })
        );
    }

    #[test]
    fn buttons_keep_their_value() {
        assert!(body(&card(), Ping::None, false).get("components").is_none());
        let card = Card {
            buttons: pressable(7),
            ..card()
        };
        let body = body(&card, Ping::None, false);
        let rows = body["components"].as_array().unwrap();
        let rows: Vec<_> = rows
            .iter()
            .map(|r| r["components"].as_array().unwrap())
            .collect();
        assert_eq!(rows.iter().map(|row| row.len()).collect::<Vec<_>>(), [5, 2]);
        assert_eq!(rows[1][1]["custom_id"], "execute:6");
        assert_eq!(rows[1][1]["label"], "Do 6");
    }

    #[test]
    fn an_image_is_shown_in_the_embed() {
        let body = body(&card(), Ping::None, true);
        assert_eq!(body["embeds"][0]["image"]["url"], "attachment://chart.png");
        assert_eq!(
            body["attachments"],
            json!([{ "id": 0, "filename": "chart.png" }])
        );
    }
}
