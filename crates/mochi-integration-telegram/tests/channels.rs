//! Channels: notifications posted there, and the owner told a channel's id.

mod common;

use common::{card, message, now_s, options, Plugin, GROUP};
use mochi_integration_telegram::fake::{FakeTelegram, Reply, BOT_ID, CHANNEL, CHANNEL_NAME};
use mochi_plugin_protocol::integration::{
    Button, CardDelivery, ConnectionState, IntegrationEvent, IntegrationRequest,
};
use serde_json::{json, Value};

/// The bot made an admin of `chat`, a channel, by `user`.
fn made_admin(user: i64, chat: i64) -> Value {
    let bot = json!({ "id": BOT_ID, "is_bot": true, "first_name": "Mochi" });
    json!({
        "chat": { "id": chat, "type": "channel", "title": "Other" },
        "from": { "id": user, "is_bot": false, "first_name": format!("User{user}") },
        "date": now_s(),
        "old_chat_member": { "status": "left", "user": bot },
        "new_chat_member": { "status": "administrator", "user": bot, "can_post_messages": true },
    })
}

#[tokio::test]
async fn a_channel_gets_posts_without_mentions_buttons_or_menus() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::start(options(&fake));
    plugin.configure(&["42"], &[GROUP, CHANNEL]).await;
    assert_eq!(plugin.until(ConnectionState::Connected).await, None);
    let places = plugin.places().await;
    let channel = places.iter().find(|place| place.id == CHANNEL).unwrap();
    assert_eq!(channel.name, "News (channel)");
    assert!(!channel.private);
    for request in fake.requests("setMyCommands") {
        assert_ne!(request.json()["scope"]["chat_id"], -100700, "{request:?}");
    }
    assert!(fake
        .requests("setMyCommands")
        .iter()
        .any(|r| r.json()["scope"]["chat_id"] == -100500));
    let mut with_buttons = card();
    with_buttons.buttons = vec![Button {
        label: "Close".into(),
        value: "close:1".into(),
    }];
    for delivery in [CardDelivery::On, CardDelivery::Ping] {
        plugin
            .call(IntegrationRequest::Deliver {
                destination: CHANNEL.into(),
                delivery,
                users: vec!["42".into()],
                card: with_buttons.clone(),
            })
            .await
            .unwrap();
    }
    let sent = fake.requests("sendMessage");
    let (on, ping) = (sent[0].json(), sent[1].json());
    assert_eq!(on["chat_id"], -100700);
    assert_eq!(on["disable_notification"], true);
    assert_eq!(ping["disable_notification"], false);
    for body in [&on, &ping] {
        assert_eq!(body["text"], "! Agent paused\nAgent: grid_1", "{body}");
        assert!(body.get("reply_markup").is_none(), "{body}");
        assert!(!body.to_string().contains("tg://user"), "{body}");
    }
    // A group still gets them.
    plugin
        .call(IntegrationRequest::Deliver {
            destination: GROUP.into(),
            delivery: CardDelivery::On,
            users: Vec::new(),
            card: with_buttons,
        })
        .await
        .unwrap();
    assert!(fake.request("sendMessage", 3).await.json()["reply_markup"].is_object());
}

/// A chat Telegram has never said is a group may be a channel, which any follower reads.
#[tokio::test]
async fn a_chat_not_known_to_be_a_group_is_posted_to_as_a_channel() {
    const UNKNOWN: &str = "-100600";
    let fake = FakeTelegram::start().await;
    fake.state().unreachable.insert(UNKNOWN.into());
    let mut plugin = Plugin::start(options(&fake));
    plugin.configure(&["42"], &[GROUP, UNKNOWN]).await;
    let reason = plugin.until(ConnectionState::Connected).await.unwrap();
    assert!(
        reason.contains("did not say who some places are"),
        "{reason}"
    );
    let mut with_buttons = card();
    with_buttons.buttons = vec![Button {
        label: "Close".into(),
        value: "close:1".into(),
    }];
    let deliver = |destination: &str| IntegrationRequest::Deliver {
        destination: destination.into(),
        delivery: CardDelivery::Ping,
        users: vec!["42".into()],
        card: with_buttons.clone(),
    };
    plugin.call(deliver(UNKNOWN)).await.unwrap();
    let body = fake.requests("sendMessage")[0].json();
    assert_eq!(body["chat_id"], -100600);
    assert!(body.get("reply_markup").is_none(), "{body}");
    assert!(!body.to_string().contains("tg://user"), "{body}");
    for method in ["setMyCommands", "deleteMyCommands"] {
        for request in fake.requests(method) {
            // The body, not the request, whose path holds the token.
            let body = request.json();
            assert_ne!(body["scope"]["chat_id"], -100600, "{method} {body}");
        }
    }
    // Once Telegram says it is a group, it is one.
    fake.change(|state| {
        state.unreachable.clear();
        let group = json!({ "id": -100600, "type": "supergroup", "title": "Desk" });
        state.chats.insert(UNKNOWN.into(), group);
    });
    assert_eq!(plugin.until(ConnectionState::Connected).await, None);
    assert!(fake
        .requests("setMyCommands")
        .iter()
        .any(|r| r.json()["scope"]["chat_id"] == -100600));
    plugin.call(deliver(UNKNOWN)).await.unwrap();
    let body = fake.request("sendMessage", 2).await.json();
    assert!(body["reply_markup"].is_object(), "{body}");
    assert!(body.to_string().contains("tg://user"), "{body}");
}

#[tokio::test]
async fn a_channel_found_after_a_failed_look_gets_no_menu_cleanup() {
    let fake = FakeTelegram::start().await;
    // Telegram cannot be asked about the person or the channel, and refuses a menu.
    fake.answer("getChat", Reply::Status(500, json!({ "ok": false })));
    fake.answer("getChat", Reply::Status(500, json!({ "ok": false })));
    fake.answer(
        "setMyCommands",
        Reply::Status(400, json!({ "ok": false, "error_code": 400 })),
    );
    let mut plugin = Plugin::start(options(&fake));
    plugin.configure(&["42"], &[CHANNEL]).await;
    let reason = plugin.until(ConnectionState::Connected).await.unwrap();
    assert!(reason.contains("menus could not be set up"), "{reason}");
    assert_eq!(plugin.until(ConnectionState::Connected).await, None);
    // The channel was not known to be a group, so the failed setup gave it no menu to remove.
    for method in ["setMyCommands", "deleteMyCommands"] {
        for request in fake.requests(method) {
            assert_ne!(request.json()["scope"]["chat_id"], -100700, "{request:?}");
        }
    }
}

#[tokio::test]
async fn a_public_channel_is_allowed_by_its_name() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::start(options(&fake));
    plugin.configure(&["42"], &[CHANNEL_NAME]).await;
    assert_eq!(plugin.until(ConnectionState::Connected).await, None);
    let places = plugin.places().await;
    assert!(
        places
            .iter()
            .any(|p| p.id == CHANNEL_NAME && p.name == "News (channel)"),
        "{places:?}"
    );
    assert!(fake
        .requests("setMyCommands")
        .iter()
        .all(|r| r.json()["scope"]["chat_id"] != CHANNEL_NAME));
    plugin
        .deliver(CHANNEL_NAME, CardDelivery::On, &[])
        .await
        .unwrap();
    assert_eq!(
        fake.requests("sendMessage")[0].json()["chat_id"],
        CHANNEL_NAME
    );
}

#[tokio::test]
async fn a_channel_the_bot_cannot_post_in_is_named() {
    let fake = FakeTelegram::start().await;
    fake.state()
        .bot_in
        .insert(CHANNEL.into(), json!({ "status": "member" }));
    fake.state().chats.insert(
        "@traders".into(),
        json!({ "id": -100500, "type": "supergroup", "title": "Traders" }),
    );
    let mut plugin = Plugin::start(options(&fake));
    plugin.configure(&["42"], &[CHANNEL, "@traders"]).await;
    let reason = plugin.until(ConnectionState::Connected).await.unwrap();
    assert!(
        reason.contains("The bot cannot post in the channel -100700."),
        "{reason}"
    );
    assert!(
        reason.contains("@traders is a group: allow it by its id"),
        "{reason}"
    );
    // An admin who may not post cannot either; one who may is fine.
    let admin = |post: bool| json!({ "status": "administrator", "can_post_messages": post });
    fake.state().bot_in.insert(CHANNEL.into(), admin(false));
    plugin.configure(&["42"], &[CHANNEL]).await;
    let reason = plugin.until(ConnectionState::Connected).await.unwrap();
    assert!(reason.contains("cannot post in the channel"), "{reason}");
    fake.state().bot_in.insert(CHANNEL.into(), admin(true));
    assert_eq!(plugin.until(ConnectionState::Connected).await, None);
}

#[tokio::test]
async fn whoever_on_the_list_makes_the_bot_a_channel_admin_is_told_its_id() {
    let fake = FakeTelegram::start().await;
    let mut plugin = Plugin::start(options(&fake));
    plugin.configure(&["42"], &[CHANNEL]).await;
    assert_eq!(plugin.until(ConnectionState::Connected).await, None);
    // A stranger, and a channel already allowed, are told nothing.
    fake.update("my_chat_member", made_admin(43, -100801));
    fake.update("my_chat_member", made_admin(42, -100700));
    fake.update("my_chat_member", made_admin(42, -100800));
    let told = fake.request("sendMessage", 1).await.json();
    assert_eq!(told["chat_id"], 42);
    assert!(told["text"].as_str().unwrap().contains("-100800"), "{told}");
    // Once a minute at most.
    fake.update("my_chat_member", made_admin(42, -100800));
    fake.update("message", message(42, 42, "/status"));
    assert!(matches!(
        plugin.relayed().await,
        IntegrationEvent::Command { .. }
    ));
    let sent = fake.requests("sendMessage");
    assert_eq!(sent.len(), 1, "{sent:?}");
}
