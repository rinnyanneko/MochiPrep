//! Outside notifications (see `runtime::notify`): which events are sent, the Discord and
//! Telegram channels, a test message, and what the desktop launcher shows. Nothing here ever returns a channel's secret.

use axum::extract::{
    rejection::{JsonRejection, QueryRejection},
    Query, State,
};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::time::{timeout_at, Duration, Instant};

use crate::runtime::notify::{
    deliver, send_client, ChannelConfig, DesktopNote, NotificationSettings, DISCORD, TELEGRAM,
};
use crate::runtime::notify_message::{Message, Wording};
use crate::runtime::notify_routing::{Delivery, NotifyRouting};
use crate::{ApiError, AppState};

/// How long the test waits for the plugins' destinations, all together.
const PLUGIN_TEST_WAIT: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Discord {
    url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Telegram {
    token: String,
    chat_id: String,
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
    /// `discord`, `telegram`, or a plugin's destination as `<plugin id>/<destination id>`.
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
            put(discord).delete(|state| remove(state, DISCORD)),
        )
        .route(
            "/api/settings/notifications/telegram",
            put(telegram).delete(|state| remove(state, TELEGRAM)),
        )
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
    input: Result<Json<NotifyRouting>, JsonRejection>,
) -> Result<Json<NotificationSettings>, ApiError> {
    let Json(routing) = input.map_err(|_| ApiError::bad_request("Choose where each event goes"))?;
    Ok(Json(
        state
            .runtime
            .call(move |runtime| {
                runtime.set_notify_routing(routing)?;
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

async fn save(
    state: &AppState,
    config: ChannelConfig,
) -> Result<Json<NotificationSettings>, ApiError> {
    Ok(Json(
        state
            .runtime
            .call(move |runtime| {
                runtime.save_notification_channel(config)?;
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
    save(&state, ChannelConfig::Discord { url }).await
}

async fn telegram(
    State(state): State<AppState>,
    input: Result<Json<Telegram>, JsonRejection>,
) -> Result<Json<NotificationSettings>, ApiError> {
    let Json(Telegram { token, chat_id }) =
        input.map_err(|_| ApiError::bad_request("Enter a Telegram bot token and chat id"))?;
    save(&state, ChannelConfig::Telegram { token, chat_id }).await
}

async fn remove(
    State(state): State<AppState>,
    channel: &'static str,
) -> Result<Json<NotificationSettings>, ApiError> {
    Ok(Json(
        state
            .runtime
            .call(move |runtime| {
                runtime.delete_notification_channel(channel)?;
                runtime.notification_settings()
            })
            .await??,
    ))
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
    let (channels, plugins, message) = state
        .runtime
        .call(|runtime| {
            let message = Message::test(&runtime.notify_wording(), crate::runtime::unix_ms());
            let plugins = runtime.test_integrations(&message)?;
            Ok::<_, ApiError>((runtime.notification_channels(), plugins, message))
        })
        .await??;
    if channels.is_empty() && plugins.is_empty() {
        return Err(ApiError::bad_request(
            "Set up Discord, Telegram or an integration first",
        ));
    }
    let client = send_client();
    let mut results = Vec::new();
    for channel in &channels {
        let outcome = deliver(&client, channel, &message, Delivery::On, &[]).await;
        results.push(TestResult {
            channel: channel.channel().into(),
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
