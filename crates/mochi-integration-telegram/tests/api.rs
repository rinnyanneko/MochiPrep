//! The Bot API client against a fake Telegram.

use std::time::Duration;

use mochi_integration_telegram::api::{Api, Base, Failure, Limits};
use mochi_integration_telegram::fake::{FakeTelegram, Reply, CHANNEL, TOKEN};
use mochi_plugin_protocol::integration::IntegrationError;
use serde_json::json;
use zeroize::Zeroizing;

fn api(fake: &FakeTelegram) -> Api {
    api_within(fake, Duration::from_millis(500))
}

fn api_within(fake: &FakeTelegram, call: Duration) -> Api {
    let base = Base::fake(&fake.address()).unwrap();
    let limits = Limits {
        call,
        ..Limits::default()
    };
    Api::new(base, Zeroizing::new(TOKEN.into()))
        .unwrap()
        .limits(limits)
}

fn hello() -> serde_json::Value {
    json!({ "chat_id": 42, "text": "hi" })
}

#[tokio::test]
async fn a_message_is_posted_once() {
    let fake = FakeTelegram::start().await;
    api(&fake).send(&hello()).await.unwrap();
    let sent = fake.requests("sendMessage");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].http, "POST");
    assert_eq!(sent[0].path, format!("/bot{TOKEN}/sendMessage"));
    assert_eq!(sent[0].json(), hello());
}

#[tokio::test]
async fn a_short_rate_limit_is_waited_out() {
    let fake = FakeTelegram::start().await;
    let slow = json!({ "ok": false, "error_code": 429, "description": "Too Many Requests: retry after 1", "parameters": { "retry_after": 1 } });
    fake.answer("sendMessage", Reply::Status(429, slow));
    let api = api_within(&fake, Duration::from_secs(10));
    api.send(&hello()).await.unwrap();
    assert_eq!(fake.requests("sendMessage").len(), 2);
}

/// The limit is for the whole call, so a wait that does not fit in it is not begun.
#[tokio::test]
async fn a_rate_limit_longer_than_the_call_is_refused_at_once() {
    let fake = FakeTelegram::start().await;
    let slow = json!({ "ok": false, "error_code": 429, "description": "x", "parameters": { "retry_after": 1 } });
    fake.answer("sendMessage", Reply::Status(429, slow));
    let refused = api(&fake).send(&hello()).await;
    assert!(
        matches!(refused, Err(Failure::Refused { status: 429, .. })),
        "{refused:?}"
    );
    assert_eq!(fake.requests("sendMessage").len(), 1);
}

#[tokio::test]
async fn a_long_rate_limit_is_refused() {
    let fake = FakeTelegram::start().await;
    let slow = json!({ "ok": false, "error_code": 429, "description": "x", "parameters": { "retry_after": 60 } });
    fake.answer("sendMessage", Reply::Status(429, slow));
    let refused = api(&fake).send(&hello()).await;
    assert!(
        matches!(refused, Err(Failure::Refused { status: 429, .. })),
        "{refused:?}"
    );
    assert_eq!(fake.requests("sendMessage").len(), 1);
}

#[tokio::test]
async fn an_unknown_outcome_is_not_sent_again() {
    for reply in [
        Reply::Status(502, json!({ "ok": false })),
        Reply::Held,
        Reply::Dropped,
    ] {
        let fake = FakeTelegram::start().await;
        fake.answer("sendMessage", reply);
        assert_eq!(api(&fake).send(&hello()).await, Err(Failure::Unknown));
        assert_eq!(fake.requests("sendMessage").len(), 1);
    }
}

#[tokio::test]
async fn a_photo_goes_with_its_caption() {
    let fake = FakeTelegram::start().await;
    let png = vec![0x89, b'P', b'N', b'G', 0, 1, 2, 255];
    let entities = json!([{ "type": "bold", "offset": 0, "length": 2 }]);
    let body = json!({ "chat_id": -100500, "caption": "BTC 1h", "caption_entities": entities });
    api(&fake).send_photo(&body, png.clone()).await.unwrap();
    let sent = &fake.requests("sendPhoto")[0];
    let parts = sent.parts();
    let part = |name: &str| {
        parts
            .iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("{name}"))
    };
    assert_eq!(part("chat_id").body, b"-100500");
    assert_eq!(part("caption").body, b"BTC 1h");
    let read: serde_json::Value = serde_json::from_slice(&part("caption_entities").body).unwrap();
    assert_eq!(read, entities);
    assert_eq!(part("photo").content_type.as_deref(), Some("image/png"));
    assert_eq!(part("photo").body, png);
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let fake = FakeTelegram::start().await;
    let elsewhere = FakeTelegram::start().await;
    let to = format!("{}/bot{TOKEN}/sendMessage", elsewhere.address());
    fake.answer("sendMessage", Reply::Redirect(to));
    assert!(api(&fake).send(&hello()).await.is_err());
    assert!(elsewhere.requests("").is_empty());
}

#[tokio::test]
async fn a_migrated_chat_is_reported() {
    let fake = FakeTelegram::start().await;
    let moved = json!({ "ok": false, "error_code": 400, "description": "Bad Request: group chat was upgraded to a supergroup chat", "parameters": { "migrate_to_chat_id": -1001234 } });
    fake.answer("sendMessage", Reply::Status(400, moved));
    let failed = api(&fake).send(&hello()).await;
    assert_eq!(failed, Err(Failure::Migrated("-1001234".into())));
}

#[tokio::test]
async fn a_wrong_token_and_another_reader_are_told_apart() {
    let fake = FakeTelegram::start().await;
    fake.state().conflict = true;
    assert_eq!(api(&fake).updates(0).await, Err(Failure::Conflict));
    fake.state().token = "9:zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz".into();
    assert_eq!(
        api(&fake).me().await.map(|me| me.id),
        Err(Failure::Unauthorized)
    );
}

#[tokio::test]
async fn the_bot_and_its_places_are_read() {
    let fake = FakeTelegram::start().await;
    let api = api(&fake);
    let me = api.me().await.unwrap();
    assert_eq!((me.id.as_str(), me.username.as_str()), ("1000", "MochiBot"));
    let ann = api.chat("42").await.unwrap();
    assert_eq!((ann.name.as_str(), ann.private), ("Ann", true));
    let group = api.chat("-100500").await.unwrap();
    assert_eq!((group.name.as_str(), group.private), ("Traders", false));
    assert!(matches!(
        api.chat("7").await,
        Err(Failure::Refused { status: 400, .. })
    ));
    fake.update("message", json!({ "text": "x" }));
    let updates = api.updates(0).await.unwrap();
    assert_eq!(updates[0]["message"]["text"], "x");
    let asked = fake.requests("getUpdates")[0].json();
    assert_eq!(asked["timeout"], 50);
    assert_eq!(
        asked["allowed_updates"],
        json!(["message", "callback_query", "my_chat_member"])
    );
}

#[tokio::test]
async fn a_channel_and_whether_the_bot_may_post_there_are_read() {
    let fake = FakeTelegram::start().await;
    let api = api(&fake);
    let news = api.chat(CHANNEL).await.unwrap();
    assert_eq!(
        (news.name.as_str(), news.private, news.channel),
        ("News", false, true)
    );
    assert!(!api.chat("-100500").await.unwrap().channel);
    assert_eq!(api.may_post(CHANNEL, "1000").await, Ok(true));
    let asked = fake.requests("getChatMember")[0].json();
    assert_eq!(asked, json!({ "chat_id": -100700, "user_id": 1000 }));
    for (member, may) in [
        (json!({ "status": "creator" }), true),
        (
            json!({ "status": "administrator", "can_post_messages": false }),
            false,
        ),
        (json!({ "status": "administrator" }), false),
        (json!({ "status": "member" }), false),
    ] {
        fake.state().bot_in.insert(CHANNEL.into(), member.clone());
        assert_eq!(api.may_post(CHANNEL, "1000").await, Ok(may), "{member}");
    }
    assert!(api.may_post("-100500", "1000").await.is_err());
}

#[test]
fn a_token_that_is_not_one_is_never_sent() {
    let base = Base::telegram();
    let good = format!("1:{}", "a".repeat(35));
    assert!(Api::new(base.clone(), Zeroizing::new(good.clone())).is_ok());
    let bad = [
        format!("1:abc def{}", "a".repeat(30)),
        format!("{good}\n"),
        format!("{good}/x"),
        format!("../{good}"),
        "1:short".into(),
        format!("{}:{}", "1".repeat(21), "a".repeat(35)),
        String::new(),
    ];
    for token in bad {
        assert!(
            matches!(
                Api::new(base.clone(), Zeroizing::new(token.clone())),
                Err(Failure::Unauthorized)
            ),
            "{token:?}"
        );
    }
}

fn said(error: &IntegrationError) -> String {
    match error {
        IntegrationError::Refused { text } | IntegrationError::Unknown { text } => text.clone(),
        other => format!("{other:?}"),
    }
}

#[test]
fn a_failure_never_names_the_token() {
    let all = [
        Failure::Unauthorized,
        Failure::Conflict,
        Failure::Refused {
            status: 403,
            code: Some(403),
        },
        Failure::Refused {
            status: 400,
            code: None,
        },
        Failure::Refused {
            status: 429,
            code: Some(429),
        },
        Failure::Migrated("-100".into()),
        Failure::Unknown,
    ];
    for failure in all {
        let error = IntegrationError::from(failure.clone());
        for text in [format!("{failure:?}"), format!("{error:?}"), said(&error)] {
            assert!(
                !text.contains(TOKEN) && !text.contains("api.telegram.org"),
                "{text}"
            );
        }
    }
    let blocked = IntegrationError::from(Failure::Refused {
        status: 403,
        code: Some(403),
    });
    assert!(said(&blocked).contains("has not started a chat with the bot, or blocked it"));
}

#[test]
fn only_telegram_gets_the_token() {
    for address in [
        "https://api.telegram.org",
        "http://api.telegram.org",
        "http://api.telegram.org.evil.example",
        "http://user@127.0.0.1:1",
        "http://localhost.evil.example:1",
        "ftp://127.0.0.1:1",
    ] {
        assert!(Base::fake(address).is_none(), "{address}");
    }
    assert!(Base::fake("http://127.0.0.1:1").is_some());
    assert_eq!(Base::telegram().host(), "api.telegram.org");
}
