//! Settings, places and notifications, over the plugin's own protocol.
#![cfg(feature = "fake")]

mod common;

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

use common::{options, Plugin, SECRET};
use mochi_integration_discord::fake::{FakeDiscord, Reply, APP, TOKEN};
use mochi_integration_discord::rest::Limits;
use mochi_plugin_protocol::integration::{CardDelivery, ConnectionState, IntegrationError};
use serde_json::json;

const CHANNEL: &str = "POST /channels/500/messages";
const DM: &str = "POST /channels/7742/messages";
const BAD_TOKEN: &str = "Discord does not accept this bot token";

async fn ids(plugin: &mut Plugin) -> Vec<String> {
    let places = plugin.places().await;
    places.into_iter().map(|place| place.id).collect()
}

#[tokio::test]
async fn it_connects_and_lists_its_places() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    let places = plugin.places().await;
    let shown: Vec<_> = places
        .iter()
        .map(|p| {
            (
                p.id.as_str(),
                p.name.as_str(),
                p.private,
                p.deliveries.len(),
            )
        })
        .collect();
    assert_eq!(
        shown,
        [("dm:42", "@user42", true, 2), ("500", "#alerts", false, 2)]
    );
    let commands = fake.requests(&format!("PUT /applications/{APP}/commands"));
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].json().as_array().unwrap().len(), 18);
    // Looking sent no one a message.
    assert!(fake.requests(CHANNEL).is_empty() && fake.requests(DM).is_empty());
}

#[tokio::test]
async fn a_private_message_is_silent_unless_it_pings() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    let dm = "dm:42";
    plugin.deliver(dm, CardDelivery::On, &[]).await.unwrap();
    plugin
        .deliver(dm, CardDelivery::Ping, &["42"])
        .await
        .unwrap();
    let sent = fake.requests(DM);
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].json()["flags"], 4096);
    assert!(sent[1].json().get("flags").is_none());
    assert!(sent[1].json().get("content").is_none());
}

#[tokio::test]
async fn a_channel_ping_mentions_the_given_users() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    for (delivery, users) in [
        (CardDelivery::On, ["42"].as_slice()),
        (CardDelivery::Ping, &["42"]),
        (CardDelivery::Ping, &[]),
    ] {
        plugin.deliver("500", delivery, users).await.unwrap();
    }
    let sent: Vec<_> = fake.requests(CHANNEL).iter().map(|r| r.json()).collect();
    let silent = json!({ "parse": [] });
    let loud = json!({ "parse": [], "users": ["42"] });
    let mentions: Vec<_> = sent.iter().map(|m| m["allowed_mentions"].clone()).collect();
    assert_eq!(mentions, [silent.clone(), loud, silent]);
    assert_eq!(sent[1]["content"], "<@42>");
}

#[tokio::test]
async fn a_place_that_is_not_allowed_gets_nothing() {
    let fake = FakeDiscord::start().await;
    fake.state().channels.insert("501".into(), "other".into());
    let mut plugin = Plugin::connected(&fake).await;
    plugin.configure(&[], &["501"]).await;
    plugin.status().await;
    let before = fake.requests("POST").len();
    for place in ["500", "dm:42", "dm:500", "42", ""] {
        let refused = plugin.deliver(place, CardDelivery::On, &[]).await;
        assert!(
            matches!(refused, Err(IntegrationError::Invalid { .. })),
            "{place}"
        );
    }
    assert_eq!(fake.requests("POST").len(), before);
    plugin.deliver("501", CardDelivery::On, &[]).await.unwrap();
}

#[tokio::test]
async fn a_wrong_token_is_refused_and_a_new_one_works() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::start(options(&fake));
    for wrong in ["wrong", "not\na header"] {
        plugin.config.insert("token".into(), wrong.into());
        plugin.configure(&["42"], &[]).await;
        let refused = (ConnectionState::Refused, Some(BAD_TOKEN.to_string()));
        assert_eq!(plugin.status().await, refused);
    }
    // Nothing was tried again, and no connection was opened.
    assert_eq!(fake.state().requests.len(), 1);
    assert!(fake.state().connections.is_empty());
    plugin.config.insert("token".into(), TOKEN.into());
    plugin.configure(&["42"], &[]).await;
    assert_eq!(plugin.status().await, (ConnectionState::Connected, None));
}

#[tokio::test]
async fn a_token_reset_while_it_runs_is_reported() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    fake.close(4004);
    let refused = (ConnectionState::Refused, Some(BAD_TOKEN.to_string()));
    assert_eq!(plugin.status().await, refused);
    // Saving the same token again tries again.
    plugin.configure(&["42"], &["500"]).await;
    assert_eq!(plugin.status().await, (ConnectionState::Connected, None));
}

#[tokio::test]
async fn a_new_access_list_keeps_the_connection() {
    let fake = FakeDiscord::start().await;
    fake.state().channels.insert("501".into(), "other".into());
    let mut plugin = Plugin::connected(&fake).await;
    // The same list again is reported too: MochiPrep waits for it.
    for _ in 0..2 {
        plugin.configure(&["43"], &["501"]).await;
        assert_eq!(plugin.status().await, (ConnectionState::Connected, None));
        assert_eq!(ids(&mut plugin).await, ["dm:43", "501"]);
    }
    assert_eq!(fake.state().connections.len(), 1);
    assert_eq!(fake.requests("PUT").len(), 1);
}

/// MochiPrep asks for the places right after it sends a list, before Discord was looked at again.
#[tokio::test]
async fn a_place_taken_off_the_list_is_gone_at_once() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    fake.answer("GET /channels/501", Reply::Held);
    plugin.configure(&["42"], &["501"]).await;
    assert_eq!(ids(&mut plugin).await, ["dm:42"]);
    plugin.configure(&[], &["501"]).await;
    assert!(ids(&mut plugin).await.is_empty());
    fake.release();
}

/// A look that began before the list changed must not report the places of the old one.
#[tokio::test]
async fn places_of_an_earlier_list_are_not_reported() {
    let fake = FakeDiscord::start().await;
    fake.answer("GET /channels/500", Reply::Held);
    let mut plugin = Plugin::start(options(&fake));
    plugin.configure(&[], &["500"]).await;
    fake.request("GET /channels/500", 1).await;
    plugin.configure(&["42"], &[]).await;
    fake.release();
    assert_eq!(plugin.status().await, (ConnectionState::Connected, None));
    assert_eq!(ids(&mut plugin).await, ["dm:42"]);
}

#[tokio::test]
async fn another_token_replaces_the_connection() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    fake.state().token = "another".into();
    plugin.config.insert("token".into(), "another".into());
    let before = fake.state().requests.len();
    plugin.configure(&["42"], &["500"]).await;
    assert_eq!(plugin.status().await, (ConnectionState::Connected, None));
    fake.until("the old socket's end", |s| (s.ended == 1).then_some(()))
        .await;
    let state = fake.state();
    let later = &state.requests[before..];
    assert!(!later.is_empty());
    assert!(later
        .iter()
        .all(|request| request.headers["authorization"] == "Bot another"));
}

#[tokio::test]
async fn a_bot_in_no_server_shows_its_invite_link() {
    let fake = FakeDiscord::start().await;
    fake.state().guilds = 0;
    fake.state().channels.clear();
    let mut plugin = Plugin::start(options(&fake));
    plugin.configure(&["42"], &["500"]).await;
    let reason = plugin.until(ConnectionState::Connected).await.unwrap();
    let link = "https://discord.com/oauth2/authorize?client_id=900\
                &scope=bot+applications.commands&permissions=52224";
    assert!(reason.ends_with(link), "{reason}");
    // Added to a server, it notices by itself.
    {
        let mut state = fake.state();
        state.guilds = 1;
        state.channels.insert("500".into(), "alerts".into());
    }
    assert_eq!(plugin.status().await, (ConnectionState::Connected, None));
    assert_eq!(ids(&mut plugin).await, ["dm:42", "500"]);
}

/// With empty lists nothing else is wrong, so nothing else would make it look again.
#[tokio::test]
async fn a_server_check_that_failed_is_done_again() {
    let fake = FakeDiscord::start().await;
    fake.state().guilds = 0;
    fake.answer("GET /users/@me/guilds", Reply::Status(500, json!({})));
    let mut plugin = Plugin::start(options(&fake));
    plugin.configure(&[], &[]).await;
    let reason = plugin.until(ConnectionState::Connected).await.unwrap();
    assert!(!reason.contains("https://"), "{reason}");
    let (_, reason) = plugin.status().await;
    assert!(reason.unwrap().contains("https://discord.com/oauth2/"));
}

#[tokio::test]
async fn a_channel_it_cannot_see_is_named() {
    let fake = FakeDiscord::start().await;
    {
        let mut state = fake.state();
        state.channels.insert("600".into(), "a person".into());
        state.private.push("600".into());
    }
    let mut plugin = Plugin::start(options(&fake));
    plugin.configure(&[], &["500", "501", "600"]).await;
    let reason = plugin.until(ConnectionState::Connected).await.unwrap();
    assert!(reason.contains("501") && reason.contains("600"), "{reason}");
    assert!(!reason.contains("500"), "{reason}");
    assert_eq!(ids(&mut plugin).await, ["500"]);
}

/// Discord is merely out of order: the owner's routes to the place must stay.
#[tokio::test]
async fn a_place_discord_cannot_look_up_now_stays() {
    let fake = FakeDiscord::start().await;
    fake.answer("GET /channels/500", Reply::Status(500, json!({})));
    fake.answer("POST /users/@me/channels", Reply::Status(500, json!({})));
    let mut plugin = Plugin::connected(&fake).await;
    let places = plugin.places().await;
    let names: Vec<_> = places.iter().map(|place| place.name.as_str()).collect();
    assert_eq!(names, ["@42", "#500"]);
}

#[tokio::test]
async fn commands_that_cannot_be_set_up_do_not_stop_notifications() {
    let fake = FakeDiscord::start().await;
    fake.answer("PUT", Reply::Status(400, json!({ "code": 50035 })));
    let mut plugin = Plugin::start(options(&fake));
    plugin.configure(&["42"], &["500"]).await;
    let reason = plugin.until(ConnectionState::Connected).await.unwrap();
    assert!(reason.contains("Commands could not be set up"), "{reason}");
    plugin.deliver("500", CardDelivery::On, &[]).await.unwrap();
    // The next check sets them up.
    assert_eq!(plugin.status().await, (ConnectionState::Connected, None));
    assert_eq!(fake.requests("PUT").len(), 2);
}

#[tokio::test]
async fn it_says_when_the_connection_is_lost_and_back() {
    let fake = FakeDiscord::start().await;
    let mut plugin = Plugin::connected(&fake).await;
    fake.drop_socket();
    assert_eq!(plugin.status().await, (ConnectionState::Reconnecting, None));
    assert_eq!(plugin.status().await, (ConnectionState::Connected, None));
    // Not set up again: they are the application's, not the connection's.
    assert_eq!(fake.requests("PUT").len(), 1);
}

#[tokio::test]
async fn it_writes_no_secret() {
    let fake = FakeDiscord::start().await;
    let mut options = options(&fake);
    options.limits.call = Duration::from_millis(300);
    let mut plugin = Plugin::start(options);
    plugin.configure(&["42"], &["500"]).await;
    plugin.until(ConnectionState::Connected).await;
    for reply in [
        Reply::Status(403, json!({ "message": TOKEN, "code": 50001 })),
        Reply::Status(502, json!({ "message": SECRET })),
        Reply::Status(429, json!({ "retry_after": 60 })),
        Reply::Held,
        Reply::Dropped,
    ] {
        fake.answer(CHANNEL, reply);
        let sent = plugin.deliver("500", CardDelivery::On, &[]).await;
        assert!(sent.is_err());
    }
    fake.close(4004);
    plugin.until(ConnectionState::Refused).await;
    let lines = plugin.finish().await;
    assert!(lines.len() > 6);
    for line in lines {
        for secret in [TOKEN, SECRET, "127.0.0.1"] {
            assert!(!line.contains(secret), "{line}");
        }
    }
}

#[test]
fn it_waits_as_long_as_discord_allows() {
    let limits = Limits::default();
    assert!(limits.acknowledge < Duration::from_secs(3));
    // MochiPrep gives a delivery 30 seconds.
    assert!(limits.call <= Duration::from_secs(10));
}

/// The real program, not told of any settings.
#[test]
fn the_program_ends_when_its_input_does() {
    let mut program = Command::new(env!("CARGO_BIN_EXE_mochi-integration-discord"))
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
    assert!(said.contains("\"id\":\"discord\""), "{said}");
}
