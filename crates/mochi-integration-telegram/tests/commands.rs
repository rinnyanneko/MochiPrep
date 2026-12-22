//! Commands and presses from Telegram, and the answers to them.

mod common;

use std::time::Duration;

use base64::Engine;
use common::{card, message, now_s, press, Plugin, GROUP};
use mochi_integration_telegram::api::Me;
use mochi_integration_telegram::fake::{FakeTelegram, Reply, BOT_ID};
use mochi_integration_telegram::updates::{self, Asked};
use mochi_plugin_protocol::integration::{
    Answer, Button, CardField, ConnectionState, IntegrationError, IntegrationEvent,
    IntegrationRequest, Origin,
};
use serde_json::{json, Value};

/// The interaction of the command or press read from update `id`.
fn interaction(id: i64) -> String {
    format!("{BOT_ID}:{id}")
}

/// Relays a command from user 42 in their private chat, and its interaction.
async fn listed_command(fake: &FakeTelegram, plugin: &mut Plugin, text: &str) -> String {
    let id = fake.update("message", message(42, 42, text));
    match plugin.relayed().await {
        IntegrationEvent::Command { origin, .. } => assert_eq!(origin.interaction, interaction(id)),
        other => panic!("{other:?}"),
    }
    interaction(id)
}

fn answer(buttons: &[(&str, &str)]) -> Answer {
    let mut card = card();
    card.buttons = buttons
        .iter()
        .map(|(label, value)| Button {
            label: (*label).into(),
            value: (*value).into(),
        })
        .collect();
    Answer::Card { card, image: None }
}

#[tokio::test]
async fn a_command_is_relayed_with_its_origin() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    let id = fake.update("message", message(42, -100500, "/agent@MochiBot momo"));
    match plugin.relayed().await {
        IntegrationEvent::Command { origin, name, args } => {
            let sent_at_ms = origin.sent_at_ms;
            assert_eq!(
                origin,
                Origin {
                    interaction: interaction(id),
                    user: "42".into(),
                    chat: GROUP.into(),
                    private: false,
                    sent_at_ms,
                }
            );
            assert!((sent_at_ms / 1000 - now_s()).abs() < 5);
            assert_eq!((name.as_str(), args.as_str()), ("agent", "momo"));
        }
        other => panic!("{other:?}"),
    }
    let typing = fake.request("sendChatAction", 1).await.json();
    assert_eq!(typing, json!({ "chat_id": -100500, "action": "typing" }));
}

#[tokio::test]
async fn a_stranger_gets_nothing() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    fake.update("message", message(7, 7, "/status"));
    fake.update("message", message(7, -100500, "/status"));
    fake.update("message", message(7, -100500, "/chart BTCUSDT"));
    listed_command(&fake, &mut plugin, "/status").await;
    assert!(fake.requests("sendMessage").is_empty());
    let typing: Vec<Value> = fake
        .requests("sendChatAction")
        .iter()
        .map(|r| r.json())
        .collect();
    assert!(typing.iter().all(|t| t["chat_id"] == 42), "{typing:?}");
}

#[tokio::test]
async fn anyone_in_an_allowed_group_may_use_an_open_command() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::start(common::options(&fake));
    plugin.configure_open(&["42"], &[GROUP], &["chart"]).await;
    plugin.until(ConnectionState::Connected).await;
    fake.state().chats.insert(
        "-100999".into(),
        json!({ "id": -100999, "type": "group", "title": "B" }),
    );
    let open = fake.update("message", message(7, -100500, "/chart BTCUSDT 4h"));
    for (chat, text) in [
        (-100500, "/chart BTCUSDT 4h main"),
        (-100500, "/chart BTCUSDT main"),
        (-100500, "/status"),
        (-100500, "/pause momo"),
        (-100999, "/chart BTCUSDT"),
        (7, "/chart BTCUSDT"),
    ] {
        fake.update("message", message(7, chat, text));
    }
    let help = fake.update("message", message(7, -100500, "/help"));
    for wanted in [open, help] {
        match plugin.relayed().await {
            IntegrationEvent::Command { origin, .. } => {
                assert_eq!(origin.interaction, interaction(wanted));
                assert_eq!(origin.user, "7");
            }
            other => panic!("{other:?}"),
        }
    }
    listed_command(&fake, &mut plugin, "/status").await;
}

#[tokio::test]
async fn a_listed_user_in_another_group_gets_its_id_privately() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    fake.update("message", message(42, -100999, "/status"));
    fake.update("message", message(42, -100999, "/positions"));
    listed_command(&fake, &mut plugin, "/status").await;
    let told = fake.request("sendMessage", 1).await.json();
    assert_eq!(told["chat_id"], 42);
    assert!(told["text"].as_str().unwrap().contains("-100999"), "{told}");
    // Once a minute at most, and never in that group.
    fake.update("message", message(42, -100999, "/agents"));
    listed_command(&fake, &mut plugin, "/agents").await;
    let sent = fake.requests("sendMessage");
    assert_eq!(sent.len(), 1);
    assert!(sent.iter().all(|r| r.json()["chat_id"] != -100999));
}

#[tokio::test]
async fn a_press_is_answered_then_relayed() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    let id = fake.update("callback_query", press("q1", 42, 42, "confirm:abc"));
    match plugin.relayed().await {
        IntegrationEvent::Press { origin, value } => {
            assert_eq!(value, "confirm:abc");
            assert_eq!(origin.interaction, interaction(id));
            assert!((origin.sent_at_ms / 1000 - now_s()).abs() < 5);
            assert!(origin.private);
        }
        other => panic!("{other:?}"),
    }
    let answered = fake.requests("answerCallbackQuery");
    assert_eq!(answered.len(), 1);
    assert_eq!(answered[0].json(), json!({ "callback_query_id": "q1" }));
    assert!(fake.requests("edit").is_empty());
}

#[tokio::test]
async fn a_strangers_press_only_stops_the_spinner() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    fake.update("callback_query", press("q7", 7, -100500, "confirm:abc"));
    fake.request("answerCallbackQuery", 1).await;
    listed_command(&fake, &mut plugin, "/status").await;
    assert_eq!(
        fake.requests("answerCallbackQuery")[0].json()["callback_query_id"],
        "q7"
    );
}

/// An open chart's buttons work for whoever may ask for it; nothing else does.
#[tokio::test]
async fn anyone_in_an_allowed_group_may_press_an_open_commands_button() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    plugin.configure_open(&["42"], &[GROUP], &["chart"]).await;
    for (chat, value) in [
        (-100500, "chart:BTCUSDT 4h paper_1"),
        (-100500, "confirm:abc"),
        (-100500, "pause:momo"),
        (-100500, "start:"),
        (7, "chart:BTCUSDT 4h"),
        (-100500, "chart:BTCUSDT 4h"),
    ] {
        fake.update("callback_query", press("q7", 7, chat, value));
    }
    fake.request("answerCallbackQuery", 6).await;
    match plugin.relayed().await {
        IntegrationEvent::Press { origin, value } => {
            assert_eq!((origin.user.as_str(), origin.chat.as_str()), ("7", GROUP));
            assert_eq!(value, "chart:BTCUSDT 4h");
        }
        other => panic!("{other:?}"),
    }
    listed_command(&fake, &mut plugin, "/status").await;
}

/// Telegram does not say when a button was pressed, only that it is too late to answer.
#[tokio::test]
async fn a_press_telegram_no_longer_waits_for_is_not_relayed() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    let old = json!({ "ok": false, "error_code": 400, "description": "Bad Request: query is too old and response timeout expired or query ID is invalid" });
    fake.answer("answerCallbackQuery", Reply::Status(400, old));
    fake.update("callback_query", press("q1", 42, 42, "pause:momo"));
    fake.request("answerCallbackQuery", 1).await;
    fake.update("callback_query", press("q2", 42, 42, "pause:nova"));
    match plugin.relayed().await {
        IntegrationEvent::Press { value, .. } => assert_eq!(value, "pause:nova"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn an_answer_replies_to_the_command() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    let asked = listed_command(&fake, &mut plugin, "/signals").await;
    plugin
        .respond(
            &asked,
            answer(&[("Execute", "execute:s1"), ("Dismiss", "dismiss:s1")]),
        )
        .await
        .unwrap();
    let sent = fake.requests("sendMessage")[0].json();
    assert_eq!(sent["chat_id"], 42);
    assert_eq!(
        sent["reply_parameters"],
        json!({ "message_id": 7, "allow_sending_without_reply": true })
    );
    assert_eq!(
        sent["reply_markup"]["inline_keyboard"][0][1]["callback_data"],
        "dismiss:s1"
    );
    assert_eq!(sent["text"], "! Agent paused\nAgent: grid_1");
    let again = plugin.respond(&asked, answer(&[])).await;
    assert!(
        matches!(again, Err(IntegrationError::Invalid { .. })),
        "{again:?}"
    );
    let made_up = plugin.respond("1000:999", answer(&[])).await;
    assert!(
        matches!(made_up, Err(IntegrationError::Invalid { .. })),
        "{made_up:?}"
    );
}

#[tokio::test]
async fn a_bare_agent_command_gets_buttons_of_agents() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    let id = fake.update("message", message(42, 42, "/agent"));
    let asked = match plugin.relayed().await {
        IntegrationEvent::Command { origin, name, args } => {
            assert_eq!((name.as_str(), args.as_str()), ("agent", ""));
            origin.interaction
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(asked, interaction(id));
    // The core answers with a button for each agent.
    plugin
        .respond(
            &asked,
            answer(&[("momo", "agent:agent_1"), ("grid", "agent:agent_2")]),
        )
        .await
        .unwrap();
    let keyboard = &fake.requests("sendMessage")[0].json()["reply_markup"]["inline_keyboard"];
    assert_eq!(
        keyboard[0][0],
        json!({ "text": "momo", "callback_data": "agent:agent_1" })
    );
    fake.update("callback_query", press("q1", 42, 42, "agent:agent_1"));
    match plugin.relayed().await {
        IntegrationEvent::Press { value, .. } => assert_eq!(value, "agent:agent_1"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_chart_is_a_photo() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    let png = vec![0x89, b'P', b'N', b'G', 1, 2, 3];
    let image = base64::engine::general_purpose::STANDARD.encode(&png);
    let short = listed_command(&fake, &mut plugin, "/chart BTCUSDT").await;
    let mut chart = card();
    chart.buttons = vec![Button {
        label: "4h".into(),
        value: "chart:BTCUSDT 4h".into(),
    }];
    let shown = Answer::Card {
        card: chart.clone(),
        image: Some(image.clone()),
    };
    plugin.respond(&short, shown).await.unwrap();
    let photo = &fake.requests("sendPhoto")[0];
    let parts = photo.parts();
    let part = |name: &str| {
        parts
            .iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("{name}"))
            .body
            .clone()
    };
    assert_eq!(part("caption"), b"! Agent paused\nAgent: grid_1");
    assert_eq!(part("photo"), png);
    assert!(String::from_utf8(part("reply_markup"))
        .unwrap()
        .contains("chart:BTCUSDT 4h"));
    assert!(fake.requests("sendMessage").is_empty());
    // Too long for a caption: the picture with its title, then the card.
    let long = listed_command(&fake, &mut plugin, "/chart ETHUSDT").await;
    chart.fields = (0..20)
        .map(|n| CardField {
            name: format!("F{n}"),
            value: "x".repeat(60),
        })
        .collect();
    plugin
        .respond(
            &long,
            Answer::Card {
                card: chart,
                image: Some(image),
            },
        )
        .await
        .unwrap();
    let photo = &fake.requests("sendPhoto")[1];
    let caption = photo
        .parts()
        .into_iter()
        .find(|p| p.name == "caption")
        .unwrap()
        .body;
    assert_eq!(caption, b"! Agent paused");
    let text = fake.request("sendMessage", 1).await.json();
    assert!(text["text"].as_str().unwrap().contains("F19"));
    assert_eq!(
        text["reply_markup"]["inline_keyboard"][0][0]["callback_data"],
        "chart:BTCUSDT 4h"
    );
}

#[tokio::test]
async fn a_denial_sends_nothing() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    let asked = listed_command(&fake, &mut plugin, "/status").await;
    plugin.respond(&asked, Answer::Denied).await.unwrap();
    assert!(fake.requests("sendMessage").is_empty());
    assert!(fake.requests("sendPhoto").is_empty());
}

#[tokio::test]
async fn a_new_access_list_keeps_open_answers() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    let asked = listed_command(&fake, &mut plugin, "/status").await;
    plugin.configure(&["42", "43"], &[GROUP]).await;
    plugin.respond(&asked, answer(&[])).await.unwrap();
    assert_eq!(fake.requests("sendMessage").len(), 1);
}

#[tokio::test]
async fn a_slow_answer_delays_no_other() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    let first = listed_command(&fake, &mut plugin, "/status").await;
    fake.answer("sendMessage", Reply::Held);
    let call = plugin
        .begin(IntegrationRequest::Respond {
            interaction: first,
            answer: answer(&[]),
        })
        .await;
    fake.request("sendMessage", 1).await;
    listed_command(&fake, &mut plugin, "/agents").await;
    fake.release();
    tokio::time::timeout(Duration::from_secs(10), plugin.end(call))
        .await
        .unwrap()
        .unwrap();
}

#[test]
fn an_odd_update_is_not_read() {
    let me = Me {
        id: "1000".into(),
        username: "MochiBot".into(),
    };
    let read = |update: Value| updates::read(&update, &me, 5_000);
    let mut nobody = message(42, 42, "/status");
    nobody.as_object_mut().unwrap().remove("from");
    let mut blank = press("q", 42, 42, "x");
    blank.as_object_mut().unwrap().remove("data");
    let mut inline = press("q", 42, 42, "x");
    inline.as_object_mut().unwrap().remove("message");
    let mut in_channel = press("q", 42, -100700, "x");
    in_channel["message"]["chat"]["type"] = "channel".into();
    for update in [
        json!({ "update_id": 1, "message": nobody }),
        json!({ "update_id": 2, "edited_message": message(42, 42, "/status") }),
        json!({ "update_id": 3, "channel_post": message(42, -100500, "/status") }),
        json!({ "update_id": 4, "callback_query": blank }),
        json!({ "update_id": 5, "callback_query": inline }),
        json!({ "update_id": 6, "message": message(42, 42, "hello") }),
        json!({ "update_id": 8, "callback_query": in_channel }),
    ] {
        assert!(read(update.clone()).is_none(), "{update}");
    }
    let pressed =
        read(json!({ "update_id": 7, "callback_query": press("q", 42, 42, "x") })).unwrap();
    assert_eq!(
        pressed.asked,
        Asked::Press {
            value: "x".into(),
            id: "q".into()
        }
    );
    assert_eq!(pressed.origin.sent_at_ms, 5_000);
    assert_eq!(pressed.reply_to, Some(9));
}
