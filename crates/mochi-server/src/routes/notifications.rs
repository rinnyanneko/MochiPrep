//! Outside notifications (see `runtime::notify`): which events are sent, the Discord webhook, the
//! RSS feed, a test message, and what the desktop launcher shows. Nothing here ever returns a
//! channel's secret, but for the feed's links, which are asked for on their own.

use axum::extract::{
    rejection::{JsonRejection, QueryRejection},
    Query, State,
};
use axum::http::header::CACHE_CONTROL;
use axum::response::IntoResponse;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::time::{timeout_at, Duration, Instant};

use crate::runtime::notify::{
    deliver, send_client, ChannelConfig, DesktopNote, NotificationSettings, DISCORD, RSS,
};
use crate::runtime::notify_message::{Message, Wording};
use crate::runtime::notify_routing::{Delivery, NotifyRouting};
use crate::runtime::rss_feed::RssLink;
use crate::runtime::Runtime;
use crate::{ApiError, AppState};

/// How long the test waits for the plugins' destinations, all together.
const PLUGIN_TEST_WAIT: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Discord {
    url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rss {
    port: u16,
}

#[derive(Serialize)]
struct RssLinks {
    links: Vec<RssLink>,
}

/// The app's words and colours, and whether they only fill in for none kept yet.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SaveWording {
    wording: Wording,
    only_if_unset: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct After {
    after: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TestResult {
    /// `discord`, `rss`, or a plugin's destination as `<plugin id>/<destination id>`.
    channel: String,
    ok: bool,
    /// Why it failed: a status code or the kind of network failure, never the service's text. A
    /// plugin's own text, with its secrets masked.
    error: Option<String>,
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/settings/notifications", get(read))
        .route("/api/settings/notifications/routing", put(routing))
        .route("/api/settings/notifications/wording", put(wording))
        .route(
            "/api/settings/notifications/discord",
            put(discord).delete(remove_discord),
        )
        .route("/api/settings/notifications/rss", put(rss).delete(rss_off))
        .route("/api/settings/notifications/rss/key", post(rss_key))
        .route("/api/settings/notifications/rss/links", get(rss_links))
        .route("/api/settings/notifications/test", post(test))
        .route("/api/notifications/desktop", get(desktop))
        .route("/api/notifications/desktop/test", get(desktop_test))
}

async fn read(State(state): State<AppState>) -> Result<Json<NotificationSettings>, ApiError> {
    Ok(Json(
        state
            .runtime
            .call(|runtime| runtime.notification_settings())
            .await??,
    ))
}

async fn routing(
    State(state): State<AppState>,
    input: Result<Json<serde_json::Value>, JsonRejection>,
) -> Result<Json<NotificationSettings>, ApiError> {
    let refused = || ApiError::bad_request("Choose where each event goes");
    let Json(sent) = input.map_err(|_| refused())?;
    let names_rss = sent.get("rss").is_some();
    let routing: NotifyRouting = serde_json::from_value(sent).map_err(|_| refused())?;
    Ok(Json(
        state
            .runtime
            .call(move |runtime| {
                runtime.set_notify_routing(routing, names_rss)?;
                runtime.notification_settings()
            })
            .await??,
    ))
}

async fn wording(
    State(state): State<AppState>,
    input: Result<Json<SaveWording>, JsonRejection>,
) -> Result<axum::http::StatusCode, ApiError> {
    let Json(SaveWording {
        wording,
        only_if_unset,
    }) = input
        .map_err(|_| ApiError::bad_request("The notification words or colours are not usable"))?;
    state
        .runtime
        .call(move |runtime| runtime.set_notify_wording(wording, only_if_unset))
        .await??;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// Makes one change and answers with the settings after it.
async fn changed(
    state: &AppState,
    change: impl FnOnce(&mut Runtime) -> Result<(), ApiError> + Send + 'static,
) -> Result<Json<NotificationSettings>, ApiError> {
    Ok(Json(
        state
            .runtime
            .call(move |runtime| {
                change(runtime)?;
                runtime.notification_settings()
            })
            .await??,
    ))
}

async fn discord(
    State(state): State<AppState>,
    input: Result<Json<Discord>, JsonRejection>,
) -> Result<Json<NotificationSettings>, ApiError> {
    let Json(Discord { url }) =
        input.map_err(|_| ApiError::bad_request("Enter a Discord webhook URL"))?;
    changed(&state, |runtime| {
        runtime.save_notification_channel(ChannelConfig::Discord { url })
    })
    .await
}

async fn remove_discord(
    State(state): State<AppState>,
) -> Result<Json<NotificationSettings>, ApiError> {
    changed(&state, Runtime::delete_webhook).await
}

/// Turns the RSS feed on, or moves it to another port.
async fn rss(
    State(state): State<AppState>,
    input: Result<Json<Rss>, JsonRejection>,
) -> Result<Json<NotificationSettings>, ApiError> {
    let Json(Rss { port }) =
        input.map_err(|_| ApiError::bad_request("Choose a port from 1024 to 65535"))?;
    // The port it had a moment ago may be the one asked for.
    rss_ended(&state).await?;
    changed(&state, move |runtime| runtime.turn_on_rss(port)).await
}

async fn rss_off(State(state): State<AppState>) -> Result<Json<NotificationSettings>, ApiError> {
    let settings = changed(&state, Runtime::turn_off_rss).await?;
    // Off means closed by the time the owner reads it.
    rss_ended(&state).await?;
    Ok(settings)
}

/// Waits until the ports of listeners told to end are closed.
async fn rss_ended(state: &AppState) -> Result<(), ApiError> {
    for listener in state.runtime.call(Runtime::ending_rss).await? {
        let _ = listener.await;
    }
    Ok(())
}

async fn rss_key(State(state): State<AppState>) -> Result<Json<NotificationSettings>, ApiError> {
    changed(&state, Runtime::renew_rss_link).await
}

async fn rss_links(State(state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    let links = state.runtime.call(|runtime| runtime.rss_links()).await??;
    // They hold the feed's key, which a browser would otherwise be free to write to its cache.
    Ok(([(CACHE_CONTROL, "no-store")], Json(RssLinks { links })))
}

/// The notifications after the last one the launcher saw.
async fn desktop(
    State(state): State<AppState>,
    query: Result<Query<After>, QueryRejection>,
) -> Result<Json<Vec<DesktopNote>>, ApiError> {
    let Query(After { after }) =
        query.map_err(|_| ApiError::bad_request("Say which notification was seen last"))?;
    Ok(Json(
        state
            .runtime
            .call(move |runtime| runtime.desktop_notes(after))
            .await?,
    ))
}

async fn desktop_test(State(state): State<AppState>) -> Result<Json<DesktopNote>, ApiError> {
    Ok(Json(
        state
            .runtime
            .call(|runtime| runtime.desktop_test_note())
            .await?,
    ))
}

/// Sends a test message to every configured channel now and says which arrived.
async fn test(State(state): State<AppState>) -> Result<Json<Vec<TestResult>>, ApiError> {
    let (webhook, rss, plugins, message) = state
        .runtime
        .call(|runtime| {
            let message = Message::test(&runtime.notify_wording(), crate::runtime::unix_ms());
            let plugins = runtime.test_integrations(&message)?;
            let rss = runtime.test_rss(&message);
            Ok::<_, ApiError>((runtime.webhook(), rss, plugins, message))
        })
        .await??;
    if webhook.is_none() && rss.is_none() && plugins.is_empty() {
        return Err(ApiError::bad_request(
            "Set up a place in Settings > Integrations first",
        ));
    }
    let mut results = Vec::new();
    if let Some(webhook) = webhook {
        let outcome = deliver(&send_client(), &webhook, &message, Delivery::On, &[]).await;
        results.push(TestResult {
            channel: DISCORD.into(),
            ok: outcome.is_ok(),
            error: outcome.err(),
        });
    }
    if let Some(outcome) = rss {
        results.push(TestResult {
            channel: RSS.into(),
            ok: outcome.is_ok(),
            error: outcome.err(),
        });
    }
    // All at once: the plugins have been sending since they were asked.
    let deadline = Instant::now() + PLUGIN_TEST_WAIT;
    for (key, outcome) in plugins {
        let outcome = match timeout_at(deadline, outcome).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => Err("the plugin is not running".into()),
            Err(_) => Err("timed out".into()),
        };
        results.push(TestResult {
            channel: key,
            ok: outcome.is_ok(),
            error: outcome.err(),
        });
    }
    Ok(Json(results))
}
