//! Commands and button presses from Discord, and the answers to them.
#![cfg(feature = "fake")]

mod common;

use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use common::{card, command, options, Plugin, SECRET};
use mochi_integration_discord::fake::{FakeDiscord, Reply};
use mochi_integration_discord::plugin::Options;
use mochi_plugin_protocol::integration::{
    Answer, Button, Card, Choice, ConnectionState, IntegrationError, IntegrationEvent, Origin,
};
use serde_json::{json, Value};

const ID: &str = "175928847299117063";
const EVENT: &str = "INTERACTION_CREATE";
const ORIGINAL: &str = "/webhooks/900/interaction-secret/messages/@original";

fn answer() -> Answer {
    Answer::Card {
        card: card(),
        image: None,
    }
}

fn callback(id: &str) -> String {
    format!("POST /interactions/{id}/{SECRET}/callback")
}

/// The interaction the next event is about, which is a command or a press.
async fn relayed(plugin: &mut Plugin) -> String {
    match plugin.event().await {
        IntegrationEvent::Command { origin, .. } | IntegrationEvent::Press { origin, .. } => {
            origin.interaction
        }
        other => panic!("{other:?}"),
    }
}

/// In the bot's private chat with `user`.
fn private(user: &str) -> Value {
    json!({
        "guild_id": null, "member": null, "context": 1, "channel_id": "7742", "user": { "id": user }
    })
}

/// Saves one more setting, and waits until it is in use.
async fn set(plugin: &mut Plugin, name: &str, value: &str) {
    plugin.config.insert(name.into(), value.into());
    plugin.configure(&["42"], &["500"]).await;
    plugin.until(ConnectionState::Connected).await;
}

#[tokio::test]
async fn a_command_is_acknowledged_then_relayed() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    fake.answer(&callback(ID), Reply::Held);
    fake.dispatch(EVENT, command(ID, json!({})));
    let acknowledged = fake.request(&callback(ID), 1).await.json();
    assert_eq!(acknowledged, json!({ "type": 5, "data": { "flags": 0 } }));
    // Not relayed before Discord took the acknowledgement: this status comes first.
    plugin.configure(&["42"], &["500"]).await;
    assert_eq!(plugin.status().await, (ConnectionState::Connected, None));
    fake.release();
    let expected = IntegrationEvent::Command {
        origin: Origin {
            interaction: ID.into(),
            user: "42".into(),
            chat: "500".into(),
            private: false,
            sent_at_ms: 1_462_015_105_796,
        },
        name: "agent".into(),
        args: "momo".into(),
    };
    assert_eq!(plugin.event().await, expected);
}

#[tokio::test]
async fn a_command_discord_no_longer_waits_for_is_not_relayed() {
    let fake = FakeDiscord::start().await;
    let mut options = options(&fake);
    options.limits.acknowledge = Duration::from_millis(100);
    let mut plugin = Plugin::start(options);
    plugin.configure(&["42"], &["500"]).await;
    plugin.until(ConnectionState::Connected).await;
    let late = Reply::Status(404, json!({ "code": 10062 }));
    for (id, reply) in [("1", late), ("2", Reply::Dropped), ("3", Reply::Held)] {
        fake.answer(&callback(id), reply);
        fake.dispatch(EVENT, command(id, json!({})));
        fake.request(&callback(id), 1).await;
    }
    // Discord takes the last one after all, but only once the plugin gave up on it.
    tokio::time::sleep(Duration::from_millis(300)).await;
    fake.release();
    fake.dispatch(EVENT, command("4", json!({})));
    assert_eq!(relayed(&mut plugin).await, "4");
}

#[tokio::test]
async fn a_stranger_gets_nothing_but_not_available() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    let stranger = json!({ "user": { "id": "666" } });
    let here = json!({ "member": stranger, "locale": "zh-TW" });
    // In a channel that is not allowed they do not learn more either.
    let elsewhere = json!({ "member": stranger, "channel_id": "501" });
    for (id, over, text) in [
        ("1", here, "無法使用"),
        ("2", private("666"), "Not available"),
        ("3", elsewhere, "Not available"),
    ] {
        fake.dispatch(EVENT, command(id, over));
        let said = fake.request(&callback(id), 1).await.json();
        let text = json!({ "content": text, "flags": 64, "allowed_mentions": { "parse": [] } });
        assert_eq!(said, json!({ "type": 4, "data": text }));
    }
    fake.dispatch(EVENT, command("4", json!({})));
    assert_eq!(relayed(&mut plugin).await, "4");
}

#[tokio::test]
async fn a_listed_user_elsewhere_is_told_the_channel_id() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    fake.dispatch(EVENT, command("1", json!({ "channel_id": "501" })));
    let said = fake.request(&callback("1"), 1).await.json();
    assert_eq!(said["type"], 4);
    assert_eq!(said["data"]["flags"], 64);
    let text = "This channel is not on MochiPrep's list. Its id is 501.";
    assert_eq!(said["data"]["content"], text);
    fake.dispatch(EVENT, command("2", json!({})));
    assert_eq!(relayed(&mut plugin).await, "2");
}

#[tokio::test]
async fn a_private_chat_needs_no_channel() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    fake.dispatch(EVENT, command(ID, private("42")));
    match plugin.event().await {
        IntegrationEvent::Command { origin, .. } => {
            assert!(origin.private);
            assert_eq!((origin.user.as_str(), origin.chat.as_str()), ("42", "7742"));
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_press_keeps_its_card() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    let press = json!({ "type": 3, "data": { "component_type": 2, "custom_id": "confirm:5f0c" } });
    fake.dispatch(EVENT, command(ID, press));
    match plugin.event().await {
        IntegrationEvent::Press { value, .. } => assert_eq!(value, "confirm:5f0c"),
        other => panic!("{other:?}"),
    }
    // Type 5 makes a new message; 6 and 7 would be about the pressed one.
    let acknowledged = fake.requests(&callback(ID))[0].json();
    assert_eq!(acknowledged["type"], 5);
    plugin.respond(ID, answer()).await.unwrap();
    assert_eq!(fake.requests(&format!("PATCH {ORIGINAL}")).len(), 1);
}

#[tokio::test]
async fn an_answer_replaces_the_placeholder() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    fake.dispatch(EVENT, command(ID, json!({})));
    relayed(&mut plugin).await;
    let buttons = vec![Button {
        label: "Confirm".into(),
        value: "confirm:1".into(),
    }];
    let png = b"\x89PNG\r\n\x1a\n".to_vec();
    let answer = Answer::Card {
        card: Card { buttons, ..card() },
        image: Some(STANDARD.encode(&png)),
    };
    plugin.respond(ID, answer.clone()).await.unwrap();
    let sent = fake.requests(&format!("PATCH {ORIGINAL}")).remove(0);
    assert!(sent.body.windows(png.len()).any(|w| w == png));
    let text = String::from_utf8_lossy(&sent.body);
    for part in [
        r#""custom_id":"confirm:1""#,
        // And mentions no one.
        r#""allowed_mentions":{"parse":[]}"#,
    ] {
        assert!(text.contains(part), "{text}");
    }
    for id in [ID, "999"] {
        let again = plugin.respond(id, answer.clone()).await;
        assert!(matches!(again, Err(IntegrationError::Invalid { .. })));
    }
    assert_eq!(fake.requests("PATCH").len(), 1);
}

#[tokio::test]
async fn private_answers_are_ephemeral_in_channels() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    set(&mut plugin, "private_answers", "true").await;
    for (id, over, flags) in [("1", json!({}), 64), ("2", private("42"), 0)] {
        fake.dispatch(EVENT, command(id, over));
        let acknowledged = fake.request(&callback(id), 1).await.json();
        assert_eq!(acknowledged["data"]["flags"], flags);
    }
}

#[tokio::test]
async fn a_chart_uses_the_chosen_timeframe() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    set(&mut plugin, "timeframe", "4h").await;
    let symbol = json!({ "name": "symbol", "type": 3, "value": "BTC" });
    let chart = json!({ "type": 1, "name": "chart", "options": [symbol] });
    fake.dispatch(EVENT, command(ID, json!({ "data": chart })));
    match plugin.event().await {
        IntegrationEvent::Command { args, .. } => assert_eq!(args, "BTC 4h"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_new_access_list_keeps_open_answers() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    fake.dispatch(EVENT, command(ID, json!({})));
    relayed(&mut plugin).await;
    plugin.configure(&["42", "43"], &["500"]).await;
    plugin.respond(ID, answer()).await.unwrap();
    assert_eq!(fake.requests(&format!("PATCH {ORIGINAL}")).len(), 1);
}

#[tokio::test]
async fn a_late_denial_shows_nothing_in_public() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    fake.dispatch(EVENT, command(ID, json!({ "locale": "ja" })));
    relayed(&mut plugin).await;
    plugin.respond(ID, Answer::Denied).await.unwrap();
    let all = fake.requests("");
    let [.., deleted, said] = all.as_slice() else {
        panic!("{} requests", all.len());
    };
    assert_eq!(deleted.line(), format!("DELETE {ORIGINAL}"));
    assert_eq!(said.line(), format!("POST /webhooks/900/{SECRET}"));
    assert_eq!(said.json()["flags"], 64);
    assert_eq!(said.json()["content"], "利用できません");
    assert!(fake.requests("PATCH").is_empty());
}

#[tokio::test]
async fn an_unanswered_command_is_cleaned_up() {
    let fake = FakeDiscord::start().await;
    let mut options = options(&fake);
    options.keep = Duration::from_millis(50);
    let mut plugin = Plugin::start(options);
    plugin.configure(&["42"], &["500"]).await;
    plugin.until(ConnectionState::Connected).await;
    fake.dispatch(EVENT, command(ID, json!({})));
    relayed(&mut plugin).await;
    fake.request(&format!("DELETE {ORIGINAL}"), 1).await;
    let late = plugin.respond(ID, answer()).await;
    assert!(matches!(late, Err(IntegrationError::Invalid { .. })));
}

#[tokio::test]
async fn a_refused_answer_is_cleaned_up_too() {
    let fake = FakeDiscord::start().await;
    let mut options = options(&fake);
    options.keep = Duration::from_millis(500);
    let mut plugin = Plugin::start(options);
    plugin.configure(&["42"], &["500"]).await;
    plugin.until(ConnectionState::Connected).await;
    let refused = Reply::Status(400, json!({ "code": 50035 }));
    fake.answer(&format!("PATCH {ORIGINAL}"), refused);
    fake.dispatch(EVENT, command(ID, json!({})));
    relayed(&mut plugin).await;
    let failed = plugin.respond(ID, answer()).await;
    assert!(matches!(failed, Err(IntegrationError::Refused { .. })));
    fake.request(&format!("DELETE {ORIGINAL}"), 1).await;
}

/// The time is over while the answer is on its way.
#[tokio::test]
async fn an_answer_refused_too_late_is_cleaned_up_at_once() {
    let fake = FakeDiscord::start().await;
    let mut options = options(&fake);
    options.keep = Duration::from_millis(50);
    let mut plugin = Plugin::start(options);
    plugin.configure(&["42"], &["500"]).await;
    plugin.until(ConnectionState::Connected).await;
    let edit = format!("PATCH {ORIGINAL}");
    fake.answer(&edit, Reply::Status(429, json!({ "retry_after": 0.5 })));
    fake.answer(&edit, Reply::Status(400, json!({ "code": 50035 })));
    fake.dispatch(EVENT, command(ID, json!({})));
    relayed(&mut plugin).await;
    let failed = plugin.respond(ID, answer()).await;
    assert!(matches!(failed, Err(IntegrationError::Refused { .. })));
    fake.request(&format!("DELETE {ORIGINAL}"), 1).await;
}

#[tokio::test]
async fn a_slow_acknowledgement_delays_no_other() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    fake.answer(&callback("1"), Reply::Held);
    fake.dispatch(EVENT, command("1", json!({})));
    fake.request(&callback("1"), 1).await;
    fake.dispatch(EVENT, command("2", json!({})));
    assert_eq!(relayed(&mut plugin).await, "2");
    fake.release();
    assert_eq!(relayed(&mut plugin).await, "1");
}

// ---- open commands ------------------------------------------------------------------------------

/// A chart in the listed channel, by someone not on the list; `account` names one.
fn strangers_chart(id: &str, account: bool) -> Value {
    let mut options = vec![
        json!({ "name": "symbol", "type": 3, "value": "BTC" }),
        json!({ "name": "timeframe", "type": 3, "value": "4h" }),
    ];
    if account {
        options.push(json!({ "name": "account", "type": 3, "value": "Main" }));
    }
    command(
        id,
        json!({
            "member": { "user": { "id": "666" } },
            "data": { "type": 1, "name": "chart", "options": options }
        }),
    )
}

#[tokio::test]
async fn an_open_command_from_anyone_in_a_listed_channel_is_relayed() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    plugin.configure_open(&["42"], &["500"], &["chart"]).await;
    plugin.until(ConnectionState::Connected).await;
    fake.dispatch(EVENT, strangers_chart("1", false));
    match plugin.event().await {
        IntegrationEvent::Command { origin, name, args } => {
            assert_eq!((origin.user.as_str(), name.as_str()), ("666", "chart"));
            assert_eq!(args, "BTC 4h");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(fake.requests(&callback("1"))[0].json()["type"], 5);
}

#[tokio::test]
async fn a_closed_command_from_a_stranger_is_not_relayed() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    plugin.configure_open(&["42"], &["500"], &["chart"]).await;
    plugin.until(ConnectionState::Connected).await;
    let stranger = json!({ "member": { "user": { "id": "666" } } });
    // An agent's card, a chart with an account, and an open command in a private chat.
    for (id, raw) in [
        ("1", command("1", stranger)),
        ("2", strangers_chart("2", true)),
        ("3", {
            let mut chart = strangers_chart("3", false);
            chart
                .as_object_mut()
                .unwrap()
                .extend(private("666").as_object().unwrap().clone());
            chart
        }),
    ] {
        fake.dispatch(EVENT, raw);
        let said = fake.request(&callback(id), 1).await.json();
        assert_eq!(said["data"]["content"], "Not available", "{id}");
    }
    fake.dispatch(EVENT, command("4", json!({})));
    assert_eq!(relayed(&mut plugin).await, "4");
}

#[tokio::test]
async fn a_strangers_press_is_not_relayed() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    plugin.configure_open(&["42"], &["500"], &["chart"]).await;
    plugin.until(ConnectionState::Connected).await;
    let press = json!({
        "type": 3,
        "member": { "user": { "id": "666" } },
        "data": { "component_type": 2, "custom_id": "confirm:5f0c" }
    });
    fake.dispatch(EVENT, command("1", press));
    let said = fake.request(&callback("1"), 1).await.json();
    assert_eq!(said["data"]["content"], "Not available");
    fake.dispatch(EVENT, command("2", json!({})));
    assert_eq!(relayed(&mut plugin).await, "2");
}

/// An open chart's buttons work for whoever may ask for it.
#[tokio::test]
async fn a_strangers_press_of_an_open_commands_button_is_relayed() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    plugin.configure_open(&["42"], &["500"], &["chart"]).await;
    plugin.until(ConnectionState::Connected).await;
    let press = |value: &str| {
        json!({
            "type": 3,
            "member": { "user": { "id": "666" } },
            "data": { "component_type": 2, "custom_id": value }
        })
    };
    for (id, value) in [
        ("1", "chart:BTCUSDT 4h paper_1"),
        ("2", "pause:momo"),
        ("3", "help:"),
    ] {
        fake.dispatch(EVENT, command(id, press(value)));
        let said = fake.request(&callback(id), 1).await.json();
        assert_eq!(said["data"]["content"], "Not available", "{value}");
    }
    fake.dispatch(EVENT, command("4", press("chart:BTCUSDT 4h")));
    match plugin.event().await {
        IntegrationEvent::Press { origin, value } => {
            assert_eq!(origin.user, "666");
            assert_eq!(value, "chart:BTCUSDT 4h");
        }
        other => panic!("{other:?}"),
    }
}

/// Whether Discord took a change that failed is unknown, so going back sets them again.
#[tokio::test]
async fn commands_are_set_again_after_a_change_that_failed() {
    let fake = FakeDiscord::start().await;
    // No second try by itself before the owner goes back.
    let mut plugin = Plugin::start(Options {
        check: Duration::from_secs(60),
        ..options(&fake)
    });
    plugin.configure(&["42"], &["500"]).await;
    assert_eq!(plugin.until(ConnectionState::Connected).await, None);
    fake.answer("PUT", Reply::Dropped);
    plugin.configure_open(&["42"], &["500"], &["chart"]).await;
    assert!(plugin.until(ConnectionState::Connected).await.is_some());
    plugin.configure(&["42"], &["500"]).await;
    assert_eq!(plugin.until(ConnectionState::Connected).await, None);
    assert_eq!(fake.requests("PUT").len(), 3);
}

#[tokio::test]
async fn opening_a_command_registers_the_commands_again() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    let route = &format!(
        "PUT /applications/{}/commands",
        mochi_integration_discord::fake::APP
    );
    let hidden = |body: &Value, name: &str| {
        let all = body.as_array().unwrap();
        let command = all.iter().find(|c| c["name"] == name).unwrap();
        command.get("default_member_permissions").is_some()
    };
    let first = fake.request(route, 1).await.json();
    assert!(hidden(&first, "chart"));
    plugin.configure_open(&["42"], &["500"], &["chart"]).await;
    plugin.until(ConnectionState::Connected).await;
    let second = fake.request(route, 2).await.json();
    assert!(!hidden(&second, "chart") && !hidden(&second, "help"));
    assert!(hidden(&second, "status"));
    // The same settings again set nothing.
    plugin.configure_open(&["42"], &["500"], &["chart"]).await;
    plugin.until(ConnectionState::Connected).await;
    assert_eq!(fake.requests(route).len(), 2);
}

// ---- suggestions --------------------------------------------------------------------------------

/// Someone typing "mo" in a command's `agent` option.
fn typing(id: &str) -> Value {
    let option = json!({ "name": "agent", "type": 3, "value": "mo", "focused": true });
    command(
        id,
        json!({ "type": 4, "data": { "type": 1, "name": "agent", "options": [option] } }),
    )
}

#[tokio::test]
async fn typing_an_option_asks_the_core() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::suggesting(&fake).await;
    let set = fake.requests(&format!(
        "PUT /applications/{}/commands",
        mochi_integration_discord::fake::APP
    ));
    let agent = set.last().unwrap().json();
    let agent = agent
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "agent")
        .unwrap()
        .clone();
    assert_eq!(agent["options"][0]["autocomplete"], true);
    fake.dispatch(EVENT, typing("1"));
    match plugin.event().await {
        IntegrationEvent::Suggest {
            origin,
            name,
            option,
            typed,
        } => {
            assert_eq!(origin.user, "42");
            assert_eq!(
                (name.as_str(), option.as_str(), typed.as_str()),
                ("agent", "agent", "mo")
            );
        }
        other => panic!("{other:?}"),
    }
    let choices = vec![Choice {
        name: "momo".into(),
        value: "agent_1".into(),
    }];
    plugin
        .respond("1", Answer::Choices { choices })
        .await
        .unwrap();
    let said = fake.request(&callback("1"), 1).await.json();
    assert_eq!(
        said,
        json!({ "type": 8, "data": { "choices": [{ "name": "momo", "value": "agent_1" }] } })
    );
}

/// An account's chart needs a symbol too.
#[tokio::test]
async fn a_symbol_is_suggested_when_only_account_charts_are_open() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::suggesting(&fake).await;
    let open = &["chart_account"];
    plugin.configure_open(&["42"], &["500"], open).await;
    plugin.until(ConnectionState::Connected).await;
    let option = json!({ "name": "symbol", "type": 3, "value": "b", "focused": true });
    let asking = json!({
        "type": 4,
        "member": { "user": { "id": "666" } },
        "data": { "type": 1, "name": "chart", "options": [option] }
    });
    fake.dispatch(EVENT, command("1", asking));
    match plugin.event().await {
        IntegrationEvent::Suggest { option, .. } => assert_eq!(option, "symbol"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_slow_suggestion_answers_empty() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::suggesting(&fake).await;
    fake.dispatch(EVENT, typing("1"));
    assert!(matches!(
        plugin.event().await,
        IntegrationEvent::Suggest { .. }
    ));
    // No answer in time: Discord gets no choices, and a late one is not taken.
    let said = fake.request(&callback("1"), 1).await.json();
    assert_eq!(said, json!({ "type": 8, "data": { "choices": [] } }));
    let late = plugin
        .respond(
            "1",
            Answer::Choices {
                choices: Vec::new(),
            },
        )
        .await;
    assert!(
        matches!(late, Err(IntegrationError::Invalid { .. })),
        "{late:?}"
    );
    // Someone not on the list gets no choices, and nothing is asked.
    let stranger = typing("2");
    let mut stranger = stranger.as_object().unwrap().clone();
    stranger.insert("member".into(), json!({ "user": { "id": "666" } }));
    fake.dispatch(EVENT, Value::Object(stranger));
    let said = fake.request(&callback("2"), 1).await.json();
    assert_eq!(said["data"]["choices"], json!([]));
    fake.dispatch(EVENT, command("3", json!({})));
    assert_eq!(relayed(&mut plugin).await, "3");
}
