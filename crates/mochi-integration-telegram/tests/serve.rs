//! Settings, places and notifications, through the JSON Lines and a fake Telegram.

mod common;

use std::collections::BTreeSet;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

use common::{message, options, Plugin, GROUP};
use mochi_integration_telegram::fake::{FakeTelegram, Reply, BOT_ID, TOKEN};
use mochi_integration_telegram::plugin::Options;
use mochi_plugin_protocol::integration::{
    CardDelivery, ConnectionState, Destination, IntegrationError, IntegrationEvent,
};
use serde_json::{json, Value};

const OTHER_TOKEN: &str = "654321:BBotherotherotherotherotherotherother";

fn place(id: &str, name: &str, private: bool) -> Destination {
    Destination {
        id: id.into(),
        name: name.into(),
        private,
        deliveries: BTreeSet::from([CardDelivery::On, CardDelivery::Ping]),
    }
}

/// The scopes `setMyCommands` was given, with the command names, in order.
fn menus(fake: &FakeTelegram) -> Vec<(Value, Option<String>, Vec<String>)> {
    fake.requests("setMyCommands")
        .iter()
        .map(|request| {
            let body = request.json();
            let names = body["commands"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["command"].as_str().unwrap().to_string())
                .collect();
            let language = body["language_code"].as_str().map(str::to_string);
            (body["scope"].clone(), language, names)
        })
        .collect()
}

#[tokio::test]
async fn it_connects_and_lists_its_places() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    assert_eq!(
        plugin.places().await,
        [
            place("dm:42", "Ann (private)", true),
            place(GROUP, "Traders", false)
        ]
    );
    assert_eq!(fake.requests("getMe").len(), 1);
}

#[tokio::test]
async fn a_private_message_is_silent_unless_it_pings() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    plugin
        .deliver("dm:42", CardDelivery::On, &[])
        .await
        .unwrap();
    plugin
        .deliver("dm:42", CardDelivery::Ping, &["42"])
        .await
        .unwrap();
    let sent = fake.requests("sendMessage");
    let (quiet, loud) = (sent[0].json(), sent[1].json());
    assert_eq!(quiet["chat_id"], 42);
    assert_eq!(quiet["text"], "! Agent paused\nAgent: grid_1");
    assert_eq!(quiet["disable_notification"], true);
    assert_eq!(
        quiet["link_preview_options"],
        json!({ "is_disabled": true })
    );
    assert!(quiet.get("parse_mode").is_none());
    assert_eq!(loud["disable_notification"], false);
}

#[tokio::test]
async fn a_group_ping_mentions_the_given_users() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    plugin.deliver(GROUP, CardDelivery::On, &[]).await.unwrap();
    plugin
        .deliver(GROUP, CardDelivery::Ping, &["42", "43"])
        .await
        .unwrap();
    let sent = fake.requests("sendMessage");
    let on = sent[0].json();
    assert_eq!(on["chat_id"], -100500);
    assert!(!on["entities"].to_string().contains("text_link"));
    let ping = sent[1].json();
    assert!(
        ping["text"]
            .as_str()
            .unwrap()
            .starts_with("Ann 43\n! Agent paused"),
        "{ping}"
    );
    let links: Vec<&str> = ping["entities"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["url"].as_str())
        .collect();
    assert_eq!(links, ["tg://user?id=42", "tg://user?id=43"]);
}

#[tokio::test]
async fn a_place_that_is_not_allowed_gets_nothing() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    for place in ["dm:43", "-100999", "42", ""] {
        let sent = plugin.deliver(place, CardDelivery::On, &[]).await;
        assert!(
            matches!(sent, Err(IntegrationError::Invalid { .. })),
            "{place}: {sent:?}"
        );
    }
    assert!(fake.requests("sendMessage").is_empty());
}

#[tokio::test]
async fn a_wrong_token_is_refused_and_a_new_one_works() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::start(options(&fake));
    plugin.config.insert("token".into(), "not a token".into());
    plugin.configure(&["42"], &[]).await;
    let reason = plugin.until(ConnectionState::Refused).await.unwrap();
    assert_eq!(reason, "Telegram does not accept this bot token");
    assert!(fake.requests("").is_empty());
    plugin.config.insert("token".into(), OTHER_TOKEN.into());
    plugin.configure(&["42"], &[]).await;
    plugin.until(ConnectionState::Refused).await;
    plugin.config.insert("token".into(), TOKEN.into());
    plugin.configure(&["42"], &[]).await;
    assert_eq!(plugin.until(ConnectionState::Connected).await, None);
}

#[tokio::test]
async fn a_new_access_list_keeps_reading() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::start(options(&fake));
    plugin.configure(&["42"], &[]).await;
    assert_eq!(plugin.until(ConnectionState::Connected).await, None);
    assert_eq!(plugin.places().await.len(), 1);
    plugin.configure(&["42"], &[GROUP]).await;
    assert_eq!(plugin.until(ConnectionState::Connected).await, None);
    assert_eq!(plugin.places().await.len(), 2);
    let group_menu = json!({ "type": "chat_member", "chat_id": -100500, "user_id": 42 });
    assert!(menus(&fake)
        .iter()
        .any(|(scope, _, _)| *scope == group_menu));
    fake.update("message", message(42, 42, "/status"));
    assert!(matches!(
        plugin.relayed().await,
        IntegrationEvent::Command { .. }
    ));
    assert_eq!(fake.state().most_polling, 1);
    assert_eq!(fake.requests("getMe").len(), 1);
}

#[tokio::test]
async fn a_group_menu_shows_open_commands_to_all() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::start(options(&fake));
    plugin
        .configure_open(&["42"], &[GROUP], &["chart", "trades"])
        .await;
    plugin.until(ConnectionState::Connected).await;
    let default = json!({ "type": "default" });
    assert!(fake
        .requests("deleteMyCommands")
        .iter()
        .any(|r| r.json()["scope"] == default));
    let all = menus(&fake);
    let find = |scope: Value, language: Option<&str>| {
        all.iter()
            .find(|(s, l, _)| *s == scope && l.as_deref() == language)
            .map(|(_, _, names)| names.clone())
            .unwrap_or_else(|| panic!("{scope} {language:?}"))
    };
    for language in [None, Some("zh"), Some("ja")] {
        let group = find(json!({ "type": "chat", "chat_id": -100500 }), language);
        assert_eq!(group, ["help", "chart", "trades"]);
        let member = json!({ "type": "chat_member", "chat_id": -100500, "user_id": 42 });
        assert_eq!(find(member, language).len(), 18);
        assert_eq!(
            find(json!({ "type": "chat", "chat_id": 42 }), language).len(),
            18
        );
    }
    // Nobody else gets a menu.
    assert!(all.iter().all(|(scope, _, _)| scope["type"] != "default"));
}

#[tokio::test]
async fn another_token_replaces_the_reader() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    fake.state().token = OTHER_TOKEN.into();
    plugin.config.insert("token".into(), OTHER_TOKEN.into());
    plugin.configure(&["42"], &[GROUP]).await;
    assert_eq!(plugin.until(ConnectionState::Connected).await, None);
    let before = fake.requests("").len();
    fake.update("message", message(42, 42, "/status"));
    assert!(matches!(
        plugin.relayed().await,
        IntegrationEvent::Command { .. }
    ));
    plugin
        .deliver("dm:42", CardDelivery::On, &[])
        .await
        .unwrap();
    let later = &fake.requests("")[before..];
    assert!(!later.is_empty());
    assert!(later.iter().all(|r| !r.path.contains(TOKEN)), "{later:?}");
}

#[tokio::test]
async fn a_person_who_never_wrote_to_the_bot_is_named() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::start(options(&fake));
    plugin.configure(&["42", "43"], &[GROUP, "-100999"]).await;
    let reason = plugin.until(ConnectionState::Connected).await.unwrap();
    assert!(
        reason.contains("43 has not started a chat with the bot"),
        "{reason}"
    );
    assert!(
        reason.contains("The bot is not in the group or channel -100999"),
        "{reason}"
    );
    let places = plugin.places().await;
    assert!(
        places.contains(&place("dm:43", "43 (private)", true)),
        "{places:?}"
    );
    // Once they did, it is fine.
    fake.state().chats.insert(
        "43".into(),
        json!({ "id": 43, "type": "private", "first_name": "Bo" }),
    );
    fake.state().chats.insert(
        "-100999".into(),
        json!({ "id": -100999, "type": "group", "title": "B" }),
    );
    assert_eq!(plugin.until(ConnectionState::Connected).await, None);
}

#[tokio::test]
async fn people_turned_away_are_shown_to_the_owner() {
    let fake = FakeTelegram::start().await;
    let mut options = options(&fake);
    options.forget = Duration::from_millis(1500);
    let mut plugin = Plugin::start(options);
    plugin.configure(&["42"], &[GROUP]).await;
    assert_eq!(plugin.until(ConnectionState::Connected).await, None);
    for user in [7, 8, 9, 10] {
        fake.update("message", message(user, user, "hello"));
    }
    // In a group, nobody is named.
    fake.update("message", message(11, -100500, "/status"));
    let reason = loop {
        let reason = plugin
            .until(ConnectionState::Connected)
            .await
            .unwrap_or_default();
        if reason.contains("User10 (10)") {
            break reason;
        }
    };
    assert!(
        reason.contains("User8 (8)") && reason.contains("User9 (9)"),
        "{reason}"
    );
    assert!(
        !reason.contains("User7") && !reason.contains("User11"),
        "{reason}"
    );
    // Listed, they are no longer turned away.
    let ten = json!({ "id": 10, "type": "private", "first_name": "User10" });
    fake.state().chats.insert("10".into(), ten);
    plugin.configure(&["42", "10"], &[GROUP]).await;
    let reason = loop {
        let reason = plugin
            .until(ConnectionState::Connected)
            .await
            .unwrap_or_default();
        if !reason.contains("User10") {
            break reason;
        }
    };
    assert!(reason.contains("User9 (9)"), "{reason}");
    // And after a while nobody is shown.
    loop {
        if plugin.until(ConnectionState::Connected).await.is_none() {
            break;
        }
    }
    assert!(fake.requests("sendMessage").is_empty());
}

#[tokio::test]
async fn a_redelivered_update_keeps_its_interaction() {
    let fake = FakeTelegram::start().await;
    let update = json!({ "update_id": 77, "message": message(42, 42, "/status") });
    fake.push(update.clone());
    let mut plugin = Plugin::connected(&fake).await;
    let first = match plugin.relayed().await {
        IntegrationEvent::Command { origin, name, .. } => (origin, name),
        other => panic!("{other:?}"),
    };
    assert_eq!(first.0.interaction, format!("{BOT_ID}:77"));
    assert_eq!(first.1, "status");
    plugin.finish().await;
    // Telegram did not learn it was read, and sends it again to the next start.
    fake.push(update);
    let mut again = Plugin::connected(&fake).await;
    match again.relayed().await {
        IntegrationEvent::Command { origin, .. } => {
            assert_eq!(origin.interaction, first.0.interaction)
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn it_writes_no_secret() {
    let fake = FakeTelegram::start().await;
    let mut options = options(&fake);
    options.limits.call = Duration::from_millis(300);
    let mut plugin = Plugin::start(options);
    plugin.configure(&["42"], &[GROUP]).await;
    plugin.until(ConnectionState::Connected).await;
    let said = |status: u16| json!({ "ok": false, "error_code": status, "description": TOKEN, "parameters": { "retry_after": 60 } });
    for reply in [
        Reply::Status(403, said(403)),
        Reply::Status(400, said(400)),
        Reply::Status(502, said(502)),
        Reply::Status(429, said(429)),
        Reply::Held,
        Reply::Dropped,
    ] {
        fake.answer("sendMessage", reply);
        assert!(plugin
            .deliver("dm:42", CardDelivery::On, &[])
            .await
            .is_err());
    }
    fake.state().conflict = true;
    fake.update("message", message(42, 42, "/status"));
    plugin.config.insert("token".into(), OTHER_TOKEN.into());
    plugin.configure(&["42"], &[GROUP]).await;
    plugin.until(ConnectionState::Refused).await;
    let lines = plugin.finish().await;
    assert!(lines.len() > 6);
    for line in lines {
        for secret in [TOKEN, OTHER_TOKEN, "127.0.0.1", "api.telegram.org"] {
            assert!(!line.contains(secret), "{line}");
        }
    }
}

/// The real program, not told of any settings.
#[test]
fn the_program_ends_when_its_input_does() {
    let mut program = Command::new(env!("CARGO_BIN_EXE_mochi-integration-telegram"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let hello = "{\"id\":1,\"method\":\"hello\",\"params\":{\"protocol_version\":1}}\n";
    let mut input = program.stdin.take().unwrap();
    input.write_all(hello.as_bytes()).unwrap();
    drop(input);
    let ended = program.wait_with_output().unwrap();
    assert!(ended.status.success());
    assert!(ended.stderr.is_empty());
    let said = String::from_utf8(ended.stdout).unwrap();
    assert!(said.contains("\"id\":\"telegram\""), "{said}");
}

/// Menus set up only in part are not taken as the earlier ones: going back to those still
/// removes what the failed change added.
#[tokio::test]
async fn a_menu_change_that_failed_halfway_is_undone() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::start(options(&fake));
    plugin.configure(&["42"], &[]).await;
    plugin.until(ConnectionState::Connected).await;
    // `until` holds the state: count from it, never through `fake` again.
    let set = |state: &mochi_integration_telegram::fake::State| {
        state
            .requests
            .iter()
            .filter(|r| r.method == "setMyCommands")
            .count()
    };
    fake.until("the first menus", |state| (set(state) >= 3).then_some(()))
        .await;
    let before = fake.requests("setMyCommands").len();
    // Ann's menu and the group's go; the first for the group's listed members does not.
    for _ in 0..6 {
        fake.answer(
            "setMyCommands",
            Reply::Status(200, json!({ "ok": true, "result": true })),
        );
    }
    let failed = json!({ "ok": false, "error_code": 500, "description": "try later" });
    fake.answer("setMyCommands", Reply::Status(500, failed));
    plugin.configure_open(&["42"], &[GROUP], &["chart"]).await;
    fake.until("the failed change", |state| {
        (set(state) >= before + 7).then_some(())
    })
    .await;
    plugin.configure(&["42"], &[]).await;
    let group = json!({ "type": "chat", "chat_id": -100500 });
    fake.until("the group's menu removed", |state| {
        state
            .requests
            .iter()
            .any(|r| r.method == "deleteMyCommands" && r.json()["scope"] == group)
            .then_some(())
    })
    .await;
}

/// The same for the very first menus, which nothing came before.
#[tokio::test]
async fn first_menus_that_failed_halfway_are_undone() {
    let fake = FakeTelegram::start().await;
    for _ in 0..6 {
        fake.answer(
            "setMyCommands",
            Reply::Status(200, json!({ "ok": true, "result": true })),
        );
    }
    let failed = json!({ "ok": false, "error_code": 500, "description": "try later" });
    fake.answer("setMyCommands", Reply::Status(500, failed));
    // No second try by itself before the group is taken off the list.
    let mut plugin = Plugin::start(Options {
        check: Duration::from_secs(60),
        ..options(&fake)
    });
    plugin.configure_open(&["42"], &[GROUP], &["chart"]).await;
    let problem = plugin.until(ConnectionState::Connected).await;
    assert!(problem.is_some());
    plugin.configure(&["42"], &[]).await;
    let group = json!({ "type": "chat", "chat_id": -100500 });
    fake.until("the group's menu removed", |state| {
        state
            .requests
            .iter()
            .any(|r| r.method == "deleteMyCommands" && r.json()["scope"] == group)
            .then_some(())
    })
    .await;
}

/// What removes the menus everyone would see is done again too.
#[tokio::test]
async fn a_failed_first_cleanup_is_done_again() {
    let fake = FakeTelegram::start().await;
    let failed = json!({ "ok": false, "error_code": 500, "description": "try later" });
    fake.answer("deleteMyCommands", Reply::Status(500, failed));
    let mut plugin = Plugin::start(options(&fake));
    plugin.configure(&["42"], &[]).await;
    assert!(plugin.until(ConnectionState::Connected).await.is_some());
    // The next check: the one that failed, then each language's.
    assert_eq!(plugin.until(ConnectionState::Connected).await, None);
    let cleaned = fake.requests("deleteMyCommands");
    assert_eq!(cleaned.len(), 4);
    assert!(cleaned
        .iter()
        .all(|r| r.json()["scope"] == json!({ "type": "default" })));
}
