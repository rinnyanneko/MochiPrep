//! `/api/accounts` and the per-account history reads (`app.ts` "accounts").
//!
//! Each route checks things in Node's order: Fastify parses the body before the handler runs,
//! then the handler looks the account up (404) before it parses the query.

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use mochi_core::ledger::audit_ledger;
use mochi_core::paper::{CreateAccountArgs, PaperStore, StoreFailure};
use mochi_domain::{AccountVenue, DataSource, ExchangeId, Topic};
use mochi_exchange::engine::{holds_back_targets, stop_row_awaited};
use serde_json::{json, Value};

use super::effect;
use crate::error::ApiError;
use crate::runtime::Runtime;
use crate::validate::{
    self, AccountLimitsInput, CreateAccountInput, GroupLabelInput, LimitQuery, Schema,
};
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/accounts", get(list).post(create))
        .route("/api/accounts/{id}", delete(remove))
        .route("/api/accounts/{id}/reset", post(reset))
        .route("/api/accounts/{id}/group", put(set_group))
        .route("/api/accounts/{id}/limits", put(set_limits))
        .route("/api/accounts/{id}/positions", get(positions))
        .route("/api/accounts/{id}/closed-positions", get(closed_positions))
        .route("/api/accounts/{id}/orders", get(orders))
        .route("/api/accounts/{id}/fills", get(fills))
        .route("/api/accounts/{id}/ledger", get(ledger))
        .route("/api/accounts/{id}/equity", get(equity))
        .route("/api/accounts/{id}/audit", get(audit))
}

async fn list(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let views = state
        .runtime
        .call(|runtime| {
            let accounts = runtime
                .engine()
                .store()
                .list_accounts()
                .map_err(|e| runtime.api_error(e))?;
            accounts
                .iter()
                .map(|account| runtime.account_view(&account.id))
                .collect::<Result<Vec<_>, _>>()
        })
        .await??;
    Ok(Json(Value::Array(views)))
}

async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = validate::read_body(&headers, &body)?;
    // Untrusted text reaches `Dec` here: the schema has already held `initialBalance` to
    // `^\d+(\.\d+)?$`, so the engine's parse sees no sign, exponent, hex, Infinity or NaN.
    let input: CreateAccountInput = validate::parse_input(Schema::CreateAccount, body.as_ref())?;
    let exchange = input
        .exchange
        .as_deref()
        .map(super::market::exchange_named)
        .transpose()?;
    if let Some(exchange) = exchange
        .clone()
        .filter(|exchange| *exchange != ExchangeId::okx())
    {
        let (wanted, source) = (exchange.clone(), input.source);
        state
            .runtime
            .call(move |runtime| runtime.assert_paper_market(&wanted, source))
            .await??;
        // Its contracts and prices, so the account can trade at once, and is not made where the
        // exchange cannot be reached.
        state.runtime.list_exchange(&exchange, false).await?;
    }
    let view = state
        .runtime
        .call(move |runtime| {
            // A replay account opens at replay time, which starts only once the bars are loaded.
            if input.source == DataSource::Replay {
                runtime.assert_replay_loaded()?;
            }
            let account = runtime
                .engine_mut()
                .create_account(CreateAccountArgs {
                    name: input.name,
                    source: input.source,
                    market_exchange: exchange,
                    initial_balance: Some(input.initial_balance),
                    is_demo: None,
                    config: None,
                })
                .map_err(|e| runtime.api_error(e))?;
            runtime.invalidate(&[Topic::Accounts]);
            runtime.account_view(&account.id)
        })
        .await??;
    Ok(Json(view))
}

async fn reset(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    // No body is expected, but Fastify still refuses one it cannot parse.
    validate::read_body(&headers, &body)?;
    let view = state
        .runtime
        .call(move |runtime| {
            runtime.require_account(&id)?;
            runtime
                .engine_mut()
                .reset_account(&id)
                .map_err(|e| runtime.api_error(e))?;
            runtime.invalidate(&[
                Topic::Accounts,
                Topic::Orders,
                Topic::Positions,
                Topic::Decisions,
                Topic::Arena,
            ]);
            runtime.account_view(&id)
        })
        .await??;
    Ok(Json(view))
}

/// The most characters a group name holds: it labels a row, not a note.
const GROUP_LABEL_MAX: usize = 40;

/// Every Unicode format character (category Cf, as of Unicode 15.1), which `char::is_control`
/// (category Cc) lets through: bidi marks and overrides, zero-width and joiner marks, the BOM, the
/// soft hyphen, tag characters and the rest. They draw nothing or reorder text, so they can make
/// one label look like another. Listed by range to avoid a new dependency.
fn is_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// A group name as stored: trimmed, and none when empty. A refusal is the text the owner sees.
fn group_label_input(raw: Option<&str>) -> Result<Option<String>, String> {
    let label = raw.map(str::trim).unwrap_or_default();
    if label.is_empty() {
        return Ok(None);
    }
    if label.chars().count() > GROUP_LABEL_MAX {
        return Err(format!(
            "A group name is at most {GROUP_LABEL_MAX} characters."
        ));
    }
    if label.chars().any(|c| c.is_control() || is_format_char(c)) {
        return Err("A group name cannot contain control characters.".into());
    }
    Ok(Some(label.to_string()))
}

async fn set_group(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = validate::read_body(&headers, &body)?;
    let input: GroupLabelInput = validate::parse_input(Schema::GroupLabel, body.as_ref())?;
    let view = state
        .runtime
        .call(move |runtime| {
            let account = runtime.require_account(&id)?;
            // A paper account has no exchange to share with other accounts.
            if account.venue == AccountVenue::Paper {
                return Err(ApiError::bad_request(
                    "Only exchange accounts have a group.",
                ));
            }
            let label =
                group_label_input(input.group_label.as_deref()).map_err(ApiError::bad_request)?;
            runtime
                .engine()
                .store()
                .set_account_group_label(&id, label.as_deref())
                .map_err(|e| runtime.api_error(e))?;
            runtime.invalidate(&[Topic::Accounts]);
            runtime.account_view(&id)
        })
        .await??;
    Ok(Json(view))
}

/// The owner's ceilings for an exchange account ([`Runtime::set_account_limits`]).
async fn set_limits(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = validate::read_body(&headers, &body)?;
    let view = state
        .runtime
        .call(move |runtime| {
            runtime.require_account(&id)?;
            let AccountLimitsInput {
                limits,
                shown,
                confirmation,
            } = validate::parse_input(Schema::AccountLimits, body.as_ref())?;
            runtime.set_account_limits(&id, limits, &shown, confirmation.as_deref())?;
            runtime.account_view(&id)
        })
        .await??;
    Ok(Json(view))
}

async fn remove(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    validate::read_body(&headers, &body)?;
    state
        .runtime
        .call(move |runtime| {
            runtime.require_account(&id)?;
            if has_agents(runtime, &id)? {
                return Err(ApiError::bad_request(
                    "Delete the agents using this account first",
                ));
            }
            // Its OKX session and saved keys go first, as in Node (for a paper account there
            // are none).
            runtime.disconnect_exchange(&id)?;
            let store = runtime.engine().store();
            store
                .transaction(|| -> Result<(), StoreFailure> {
                    store.delete_account_data(&id, false)
                })
                .map_err(|e| runtime.api_error(e))?;
            runtime.invalidate(&[Topic::Accounts, Topic::Orders, Topic::Positions]);
            Ok(())
        })
        .await??;
    Ok(Json(json!({ "ok": true })))
}

/// Node's `store.listAgents().some((a) => a.accountId === id)`. The agents table is read
/// directly: agents themselves are not ported yet, but an account they trade must stay.
fn has_agents(runtime: &Runtime, account_id: &str) -> Result<bool, ApiError> {
    runtime
        .connection()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM agents WHERE account_id=?)",
            [account_id],
            |row| row.get(0),
        )
        .map_err(|e| runtime.api_error(e))
}

async fn positions(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let account_id = id.clone();
    let target = state
        .runtime
        .call(move |runtime| {
            let account = runtime.require_account(&account_id)?;
            match runtime.execution(&account) {
                Ok(target) => Ok(Some(target)),
                // An exchange account with no session has no positions to show (Node's
                // `positionsOf`).
                Err(_) if account.venue != AccountVenue::Paper => Ok(None),
                Err(error) => Err(error),
            }
        })
        .await??;
    let Some(target) = target else {
        return Ok(Json(json!([])));
    };
    let views = state.runtime.engine_for(target).positions(id).await?;
    Ok(Json(
        serde_json::to_value(views).map_err(|e| ApiError::bad_request(e.to_string()))?,
    ))
}

/// The shape of every `LimitQuery` read: the account first (404), then the query (400).
async fn limited_read(
    state: AppState,
    id: String,
    query: Option<String>,
    read: impl FnOnce(&Runtime, &str, usize) -> Result<Value, ApiError> + Send + 'static,
) -> Result<Json<Value>, ApiError> {
    let value = state
        .runtime
        .call(move |runtime| {
            runtime.require_account(&id)?;
            let LimitQuery { limit } =
                validate::parse_query(Schema::LimitQuery, query.as_deref().unwrap_or(""))?;
            read(runtime, &id, limit)
        })
        .await??;
    Ok(Json(value))
}

/// A store read as JSON, its failure as Node's 400.
fn store_json<T: serde::Serialize>(
    runtime: &Runtime,
    result: Result<T, StoreFailure>,
) -> Result<Value, ApiError> {
    let value = result.map_err(|e| runtime.api_error(e))?;
    serde_json::to_value(value).map_err(|e| runtime.api_error(e))
}

async fn closed_positions(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<Value>, ApiError> {
    limited_read(state, id, query, |runtime, id, limit| {
        let account = runtime.require_account(id)?;
        if account.venue != AccountVenue::Paper {
            let rows = runtime.exchange_closed_positions(&account, limit)?;
            return serde_json::to_value(rows).map_err(|e| runtime.api_error(e));
        }
        store_json(
            runtime,
            runtime.engine().store().list_closed_positions(id, limit),
        )
    })
    .await
}

async fn orders(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<Value>, ApiError> {
    limited_read(state, id, query, |runtime, id, limit| {
        let store = runtime.engine().store();
        let rows = store
            .list_orders(id, limit)
            .map_err(|e| runtime.api_error(e))?;
        let held = held_for_stop(store, &rows).map_err(|e| runtime.api_error(e))?;
        let effects = effect::order_effects(runtime, &runtime.require_account(id)?, &rows)?;
        let mut value = store_json(runtime, Ok::<_, StoreFailure>(rows))?;
        effect::mark(&mut value, &effects);
        if let Some(list) = value.as_array_mut() {
            for index in held {
                if let Some(row) = list.get_mut(index).and_then(Value::as_object_mut) {
                    row.insert("waitsForStop".into(), Value::Bool(true));
                }
            }
        }
        Ok(value)
    })
    .await
}

/// The indexes of `rows` that are a take profit or trailing stop the engine holds back while
/// their entry's stop loss waits for the entry to finish filling. The web labels them, since they
/// show Open but are not on the exchange. Only an exchange without attached legs (Binance) writes
/// that stop row, so OKX and Bybit rows never get the field and their JSON stays as it was. The
/// stop row is read from the store when the page leaves it out.
fn held_for_stop(
    store: &impl PaperStore,
    rows: &[mochi_domain::Order],
) -> Result<Vec<usize>, StoreFailure> {
    let mut held = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let Some(stop_id) = stop_row_awaited(row) else {
            continue;
        };
        let holds = match rows.iter().find(|other| other.id == stop_id) {
            Some(stop) => holds_back_targets(stop),
            None => store
                .get_order(&stop_id)?
                .is_some_and(|stop| holds_back_targets(&stop)),
        };
        if holds {
            held.push(index);
        }
    }
    Ok(held)
}

async fn fills(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<Value>, ApiError> {
    limited_read(state, id, query, |runtime, id, limit| {
        let rows = runtime
            .engine()
            .store()
            .list_fills(id, limit)
            .map_err(|e| runtime.api_error(e))?;
        let effects = effect::fill_effects(runtime, &runtime.require_account(id)?, &rows)?;
        let mut value = store_json(runtime, Ok::<_, StoreFailure>(rows))?;
        effect::mark(&mut value, &effects);
        Ok(value)
    })
    .await
}

/// The newest `limit` events, newest first (`listLedger(id).slice(-limit).reverse()`).
async fn ledger(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<Value>, ApiError> {
    limited_read(state, id, query, |runtime, id, limit| {
        let events = runtime
            .engine()
            .store()
            .list_ledger(id, None)
            .map(|mut events| {
                let newest = events.split_off(events.len().saturating_sub(limit));
                newest.into_iter().rev().collect::<Vec<_>>()
            });
        store_json(runtime, events)
    })
    .await
}

async fn equity(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<Value>, ApiError> {
    limited_read(state, id, query, |runtime, id, limit| {
        store_json(runtime, runtime.engine().store().list_equity(id, limit))
    })
    .await
}

async fn audit(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let body = state
        .runtime
        .call(move |runtime| {
            let account = runtime.require_account(&id)?;
            // The exchange keeps the books for its accounts, so there is no local ledger to audit.
            if account.venue != AccountVenue::Paper {
                return Ok(json!({ "consistent": true, "issues": [], "notApplicable": true }));
            }
            let events = runtime
                .engine()
                .store()
                .list_ledger(&id, None)
                .map_err(|e| runtime.api_error(e))?;
            let issues = audit_ledger(&account, &events).map_err(|e| runtime.api_error(e))?;
            Ok(json!({ "consistent": issues.is_empty(), "issues": issues }))
        })
        .await??;
    Ok(Json(body))
}

#[cfg(test)]
mod tests {
    use super::group_label_input;

    #[test]
    fn an_empty_or_missing_label_clears_the_group() {
        assert_eq!(group_label_input(None), Ok(None));
        assert_eq!(group_label_input(Some("   ")), Ok(None));
    }

    #[test]
    fn a_label_is_trimmed() {
        assert_eq!(
            group_label_input(Some("  Desk A ")),
            Ok(Some("Desk A".to_string()))
        );
    }

    #[test]
    fn a_label_is_at_most_forty_characters() {
        assert_eq!(
            group_label_input(Some(&"x".repeat(41))),
            Err("A group name is at most 40 characters.".to_string())
        );
        let multibyte = "é".repeat(40);
        assert_eq!(
            group_label_input(Some(&multibyte)),
            Ok(Some(multibyte.clone()))
        );
    }

    #[test]
    fn a_label_has_no_control_characters() {
        assert_eq!(
            group_label_input(Some("a\nb")),
            Err("A group name cannot contain control characters.".to_string())
        );
    }

    #[test]
    fn a_label_has_no_invisible_format_characters() {
        for label in [
            "Desk\u{202E}A",
            "Desk\u{200B}A",
            "Desk\u{061C}A",
            "Desk\u{206A}A",
            "Desk\u{E0041}A",
        ] {
            assert_eq!(
                group_label_input(Some(label)),
                Err("A group name cannot contain control characters.".to_string())
            );
        }
        // Ordinary text, including scripts the format characters belong to, stays valid.
        for label in ["Desk A", "مكتب", "Büro 2", "デスク"] {
            assert_eq!(group_label_input(Some(label)), Ok(Some(label.to_string())));
        }
    }
}
