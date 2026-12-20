//! The REST client against a fake Discord on loopback.
#![cfg(feature = "fake")]

use std::time::Duration;

use mochi_integration_discord::fake::{FakeDiscord, Reply, APP, TOKEN};
use mochi_integration_discord::rest::{Base, Failure, Limits, Rest, USER_AGENT};
use mochi_plugin_protocol::integration::IntegrationError;
use serde_json::json;
use tokio::net::TcpListener;
use zeroize::Zeroizing;

const MESSAGES: &str = "POST /channels/500/messages";

fn rest(fake: &FakeDiscord, limits: Limits) -> Rest {
    let base = Base::fake(&fake.rest()).unwrap();
    Rest::new(base, &Zeroizing::new(TOKEN.into()), limits).unwrap()
}

fn short() -> Limits {
    Limits {
        call: Duration::from_millis(200),
        acknowledge: Duration::from_millis(200),
    }
}

#[tokio::test]
async fn a_message_is_posted_once() {
    let fake = FakeDiscord::start().await;
    let body = json!({ "content": "hi" });
    let rest = rest(&fake, Limits::default());
    assert_eq!(rest.send("500", &body).await, Ok(()));
    let sent = fake.requests(MESSAGES);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].headers["authorization"], format!("Bot {TOKEN}"));
    assert_eq!(sent[0].headers["user-agent"], USER_AGENT);
    assert_eq!(sent[0].headers["content-type"], "application/json");
    assert_eq!(sent[0].json(), body);
}

#[tokio::test]
async fn it_reads_what_it_asks_for() {
    let fake = FakeDiscord::start().await;
    let rest = rest(&fake, Limits::default());
    assert_eq!(rest.application_id().await.unwrap(), APP);
    assert!(rest.in_a_server().await.unwrap());
    let channel = rest.channel("500").await.unwrap();
    assert_eq!(
        (channel.name.as_str(), channel.guild.is_some()),
        ("alerts", true)
    );
    let dm = rest.open_dm("42").await.unwrap();
    assert_eq!((dm.channel.as_str(), dm.name.as_str()), ("7742", "user42"));
    let missing = rest.channel("501").await.err();
    let expected = Failure::Refused {
        status: 404,
        code: 10003,
    };
    assert_eq!(missing, Some(expected));
    fake.state().token = "another".into();
    assert_eq!(rest.application_id().await, Err(Failure::Unauthorized));
}

#[tokio::test]
async fn a_short_rate_limit_is_waited_out() {
    let fake = FakeDiscord::start().await;
    fake.answer(MESSAGES, Reply::Status(429, json!({ "retry_after": 0.05 })));
    let sent = rest(&fake, Limits::default()).send("500", &json!({})).await;
    assert_eq!(sent, Ok(()));
    assert_eq!(fake.requests(MESSAGES).len(), 2);
}

#[tokio::test]
async fn a_long_rate_limit_is_refused() {
    let slow = Err(Failure::Refused {
        status: 429,
        code: 0,
    });
    for said in [
        json!({ "retry_after": 60 }),
        json!({ "retry_after": -1 }),
        json!({}),
    ] {
        let fake = FakeDiscord::start().await;
        fake.answer(MESSAGES, Reply::Status(429, said));
        let sent = rest(&fake, Limits::default()).send("500", &json!({})).await;
        assert_eq!(sent, slow);
        assert_eq!(fake.requests(MESSAGES).len(), 1);
    }
    // Nor is a second short one waited out.
    let fake = FakeDiscord::start().await;
    for _ in 0..2 {
        fake.answer(MESSAGES, Reply::Status(429, json!({ "retry_after": 0.01 })));
    }
    assert_eq!(
        rest(&fake, Limits::default()).send("500", &json!({})).await,
        slow
    );
    assert_eq!(fake.requests(MESSAGES).len(), 2);
}

#[tokio::test]
async fn an_unknown_outcome_is_not_sent_again() {
    for reply in [Reply::Status(502, json!({})), Reply::Held, Reply::Dropped] {
        let fake = FakeDiscord::start().await;
        fake.answer(MESSAGES, reply);
        let sent = rest(&fake, short()).send("500", &json!({})).await;
        assert_eq!(sent, Err(Failure::Unknown));
        assert_eq!(fake.requests(MESSAGES).len(), 1);
    }
}

#[tokio::test]
async fn a_slow_or_limited_acknowledgement_is_given_up() {
    let route = "POST /interactions/1/secret/callback";
    for (reply, failure) in [
        (Reply::Held, Failure::Unknown),
        (
            Reply::Status(429, json!({ "retry_after": 0.01 })),
            Failure::Refused {
                status: 429,
                code: 0,
            },
        ),
        (
            Reply::Status(404, json!({ "code": 10062 })),
            Failure::Refused {
                status: 404,
                code: 10062,
            },
        ),
    ] {
        let fake = FakeDiscord::start().await;
        fake.answer(route, reply);
        let rest = rest(&fake, short());
        let done = rest.acknowledge("1", "secret", &json!({ "type": 5 })).await;
        assert_eq!(done, Err(failure));
        assert_eq!(fake.requests(route).len(), 1);
    }
}

/// The interaction's token is what authorises its answers; the bot's stays out of them.
#[tokio::test]
async fn answers_do_not_carry_the_bot_token() {
    let fake = FakeDiscord::start().await;
    let rest = rest(&fake, Limits::default());
    let body = json!({ "type": 5 });
    rest.acknowledge("1", "se/cret", &body).await.unwrap();
    rest.edit_answer(APP, "se/cret", &body, None).await.unwrap();
    rest.follow_up(APP, "se/cret", &body).await.unwrap();
    rest.delete_answer(APP, "se/cret").await.unwrap();
    let all = fake.requests("");
    let lines: Vec<_> = all.iter().map(|request| request.line()).collect();
    assert_eq!(
        lines,
        [
            "POST /interactions/1/se%2Fcret/callback",
            "PATCH /webhooks/900/se%2Fcret/messages/@original",
            "POST /webhooks/900/se%2Fcret",
            "DELETE /webhooks/900/se%2Fcret/messages/@original",
        ]
    );
    assert!(all.iter().all(|r| !r.headers.contains_key("authorization")));
}

#[tokio::test]
async fn an_image_goes_with_its_message() {
    let fake = FakeDiscord::start().await;
    // Bytes that are no text, and look like the end of a part.
    let png = b"\x89PNG\r\n\x1a\n\r\n--\xff\x00".to_vec();
    let body = json!({ "embeds": [] });
    let rest = rest(&fake, Limits::default());
    rest.edit_answer(APP, "secret", &body, Some(png.clone()))
        .await
        .unwrap();
    let sent = fake.requests("PATCH").remove(0);
    let kind = &sent.headers["content-type"];
    let boundary = kind.strip_prefix("multipart/form-data; boundary=").unwrap();
    let find = |what: &[u8]| sent.body.windows(what.len()).position(|w| w == what);
    for part in [
        "name=\"payload_json\"",
        "name=\"files[0]\"; filename=\"chart.png\"",
        "Content-Type: image/png",
    ] {
        assert!(find(part.as_bytes()).is_some(), "{part}");
    }
    assert!(find(body.to_string().as_bytes()).is_some());
    let image = [b"\r\n\r\n".as_slice(), &png, b"\r\n--", boundary.as_bytes()].concat();
    assert!(find(&image).is_some());
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let fake = FakeDiscord::start().await;
    let elsewhere = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let to = format!("http://{}/", elsewhere.local_addr().unwrap());
    fake.answer(MESSAGES, Reply::Redirect(to));
    let sent = rest(&fake, Limits::default()).send("500", &json!({})).await;
    assert_eq!(
        sent,
        Err(Failure::Refused {
            status: 302,
            code: 0
        })
    );
    // The call is over, so a connection made by it would be waiting here already.
    let followed = futures_util::FutureExt::now_or_never(elsewhere.accept());
    assert!(followed.is_none());
}

#[test]
fn a_failure_never_names_the_token() {
    let refused = |status, code| Failure::Refused { status, code };
    for failure in [
        Failure::Unauthorized,
        Failure::Unknown,
        refused(403, 50001),
        refused(403, 50007),
        refused(404, 10003),
        refused(429, 0),
        refused(400, 50035),
    ] {
        let error = IntegrationError::from(failure);
        let text = format!("{failure:?} {error:?} {}", failure.text());
        assert!(!text.contains(TOKEN) && !text.contains("http"), "{text}");
        assert_eq!(
            matches!(error, IntegrationError::Unknown { .. }),
            failure == Failure::Unknown
        );
    }
    let base = Base::fake("http://127.0.0.1:1").unwrap();
    let bad = Zeroizing::new(format!("{TOKEN}\n"));
    let refused = Rest::new(base, &bad, Limits::default()).err();
    assert_eq!(refused, Some(Failure::Unauthorized));
}

#[test]
fn only_discord_gets_the_token() {
    for elsewhere in [
        "http://discord.com/api/v10",
        "https://discord.com.evil.example",
        "http://127.0.0.1@evil.example/",
        "http://127.0.0.1.evil.example/",
        "https://127.0.0.1/",
        "http://localhost/",
        "nonsense",
    ] {
        assert!(Base::fake(elsewhere).is_none(), "{elsewhere}");
    }
}
