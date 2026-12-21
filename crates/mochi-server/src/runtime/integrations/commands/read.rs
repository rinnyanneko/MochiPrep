//! Commands that only look. The figures are the ones the app's pages show.

use base64::Engine;
use mochi_core::paper::PaperStore;
use mochi_decimal::Dec;
use mochi_domain::time::iso_string;
use mochi_domain::{DataSource, ExchangeId, OrderSide, PaperAccount, PositionView, Timeframe};
use mochi_plugin_protocol::integration::Button;
use mochi_store::rows::{self, Agent};
use serde_json::Value;

use super::confirm::decision_lines;
use super::parse::{Command, SIGNAL_PREFIX};
use super::reply::Reply;
use super::{account_label, text, Asked};
use crate::error::ApiError;
use crate::runtime::arena::{arena_rows, Attribution};
use crate::runtime::chart_image::{chart_png, Mark};
use crate::runtime::notify_message::{color, grouped, truncate};
use crate::runtime::plugins::display_name;
use crate::runtime::Runtime;

/// An agent's decisions its card shows.
const DECISIONS: usize = 3;
/// The characters of a suggestion's id that are shown, enough to name it.
const SIGNAL_SHOWN: usize = 8;
/// The timeframes a chart has buttons for.
const CHART_TIMEFRAMES: [&str; 3] = ["15m", "1h", "4h"];
/// The longest button value a platform carries.
const BUTTON_VALUE_MAX: usize = 64;
/// The fills `/trades` shows.
const TRADES: usize = 10;
/// The candles of a chart, and the account's latest fills it looks for marks in.
const CANDLES: usize = 120;
const FILLS: usize = 500;

impl Asked<'_> {
    pub(super) async fn read(&self, command: Command) -> Result<Reply, ApiError> {
        match command {
            Command::Status => self.status().await,
            Command::Positions { account } => self.positions(account).await,
            Command::Agents => self.agents().await,
            Command::Agent { agent } => self.agent(agent).await,
            Command::Signals => self.signals().await,
            Command::Chart {
                symbol,
                timeframe,
                account,
            } => self.chart(symbol, timeframe, account).await,
            Command::Trades { account } => self.trades(account).await,
            _ => unreachable!("not a command of this permission"),
        }
    }

    async fn status(&self) -> Result<Reply, ApiError> {
        let w = self.words;
        let accounts = self.runtime.call(|r| r.chat_accounts()).await??;
        let mut reply = Reply::new("📊", w.status);
        if accounts.is_empty() {
            return Ok(reply.note(w.no_accounts));
        }
        for account in accounts {
            let value = match self.figures(&account).await? {
                Some(lines) => lines,
                None => w.not_connected.to_string(),
            };
            reply = reply.field(account_label(w, &account), value);
        }
        Ok(reply)
    }

    /// One account's figures; `None` while it is not connected, as the last ones are old.
    async fn figures(&self, account: &PaperAccount) -> Result<Option<String>, ApiError> {
        let w = self.words;
        let Ok(engine) = self.runtime.execution(&account.id).await else {
            return Ok(None);
        };
        let row = account.clone();
        let read = self.runtime.call(move |r| {
            let armed = r.is_armed(&row.id);
            Ok::<_, ApiError>((r.balance_of(&row)?, armed))
        });
        let (balance, armed) = read.await??;
        let mut lines = vec![format!("{}: {} USDT", w.equity, money(&balance.equity))];
        // Its absence is not a reason to show nothing: a new account may have no day start.
        if let Ok(today) = engine.daily_risk(account.id.clone()).await {
            lines.push(format!("{}: {}", w.today, signed(&today.daily_pnl)));
        }
        let open = signed(&balance.unrealized_pnl);
        lines.push(format!("{}: {open}", w.open_pnl));
        if account.venue.is_live() {
            lines.push(if armed { w.armed } else { w.not_armed }.to_string());
        }
        Ok(Some(lines.join("\n")))
    }

    async fn positions(&self, only: Option<String>) -> Result<Reply, ApiError> {
        let w = self.words;
        let accounts = self.runtime.call(|r| r.chat_accounts()).await??;
        let mut reply = Reply::new("📈", w.positions);
        let mut away = Vec::new();
        for account in accounts {
            if only.as_ref().is_some_and(|id| *id != account.id) {
                continue;
            }
            let Ok(engine) = self.runtime.execution(&account.id).await else {
                away.push(format!("{}: {}", account.name, w.not_connected));
                continue;
            };
            for view in engine.positions(account.id.clone()).await? {
                let side = self.wording.side(view.position.side);
                let name = format!(
                    "{side} {} · {}",
                    view.position.symbol,
                    account_label(w, &account)
                );
                reply = reply.field(name, self.position_lines(&view));
            }
        }
        let mut notes = Vec::new();
        if reply.fields.is_empty() && away.is_empty() {
            notes.push(w.no_positions.to_string());
        }
        notes.extend(away);
        Ok(reply.note(notes.join("\n")))
    }

    /// The latest fills of the chat accounts, or of one, newest first.
    async fn trades(&self, only: Option<String>) -> Result<Reply, ApiError> {
        let w = self.words;
        let read = self.runtime.call(move |r| {
            let mut found = Vec::new();
            for account in r.chat_accounts()? {
                if only.as_ref().is_some_and(|id| *id != account.id) {
                    continue;
                }
                let fills = r.engine().store().list_fills(&account.id, TRADES);
                let fills = fills.map_err(|e| r.api_error(e))?;
                found.extend(fills.into_iter().map(|fill| (fill, account.clone())));
            }
            Ok::<_, ApiError>(found)
        });
        let mut found = read.await??;
        // Newest first. Of one time, an account's stay as they were read, the last recorded
        // first: ids are random, so they say nothing about the order.
        found.sort_by_key(|(fill, _)| std::cmp::Reverse(fill.ts));
        let mut reply = Reply::new("🧾", w.recent_trades);
        if found.is_empty() {
            return Ok(reply.note(w.no_trades));
        }
        for (fill, account) in found.into_iter().take(TRADES) {
            let side = match fill.side {
                OrderSide::Buy => w.buy,
                OrderSide::Sell => w.sell,
            };
            let name = format!("{side} {} · {}", fill.symbol, account_label(w, &account));
            let lines = [
                format!("{}: {}", w.quantity, grouped(&fill.quantity)),
                format!("{}: {}", w.price, grouped(&fill.price)),
                format!("{}: {}", w.fee, grouped(&fill.fee)),
                iso_string(fill.ts),
            ];
            reply = reply.field(name, lines.join("\n"));
        }
        Ok(reply)
    }

    fn position_lines(&self, view: &PositionView) -> String {
        let w = self.words;
        let mut lines = vec![
            format!(
                "{}: {} · {}x",
                w.size,
                grouped(&view.position.quantity),
                view.position.leverage
            ),
            format!("{}: {}", w.entry, grouped(&view.position.entry_price)),
        ];
        for (name, price) in [
            (w.mark, &view.mark_price),
            (w.stop, &view.stop_loss),
            (w.target, &view.take_profit),
        ] {
            if let Some(price) = price {
                lines.push(format!("{name}: {}", grouped(price)));
            }
        }
        let open = signed(&view.unrealized_pnl);
        lines.push(format!("{}: {open}", w.open_pnl));
        lines.join("\n")
    }

    async fn agents(&self) -> Result<Reply, ApiError> {
        let w = self.words;
        let read = self.runtime.call(|r| {
            let agents = rows::list_agents(r.connection()).map_err(|e| r.api_error(e))?;
            Ok::<_, ApiError>((agents, r.chat_accounts()?))
        });
        let (agents, accounts) = read.await??;
        let mut reply = Reply::new("🤖", w.agents);
        if agents.is_empty() {
            return Ok(reply.note(w.no_agents));
        }
        for agent in &agents {
            let account = accounts.iter().find(|a| a.id == agent.account_id);
            let account = account.map_or_else(String::new, |a| account_label(w, a));
            let value = format!(
                "{} · {}\n{account}\n{}",
                agent.symbols.join(", "),
                agent.execution_mode,
                state(agent)
            );
            reply = reply.field(agent.name.clone(), value);
        }
        Ok(reply)
    }

    async fn agent(&self, id: String) -> Result<Reply, ApiError> {
        let w = self.words;
        let read = self.runtime.call(move |r| {
            let agent = r.api_agent(&id)?;
            let account = r.require_account(&agent.account_id)?;
            let row = arena_rows(r)?.into_iter().find(|row| row.agent_id == id);
            let decisions = rows::list_decisions(r.connection(), Some(&id), DECISIONS)
                .map_err(|e| r.api_error(e))?;
            Ok::<_, ApiError>((agent, account, row, decisions))
        });
        let (agent, account, row, decisions) = read.await??;
        let mut reply = Reply::new("🤖", agent.name.clone())
            .field(w.account, account_label(w, &account))
            .field(w.pair, agent.symbols.join(", "))
            .field(w.mode, agent.execution_mode.clone())
            .field(w.status, state(&agent));
        if let Some(row) = row {
            let percent = |raw: &Option<Box<serde_json::value::RawValue>>| {
                let value = Dec::parse(raw.as_ref()?.get()).ok()?;
                Some(format!(
                    "{}%",
                    grouped(&value.to_decimal_places(1).to_fixed())
                ))
            };
            let result = match (&row.pnl, row.attribution, &row.history_unavailable) {
                (Some(pnl), _, _) => match percent(&row.return_pct) {
                    Some(share) => format!("{} USDT ({share})", signed(pnl)),
                    None => format!("{} USDT", signed(pnl)),
                },
                (None, _, Some(why)) => why.clone(),
                (None, Attribution::Shared, _) => w.no_result.to_string(),
                (None, _, _) => "—".to_string(),
            };
            reply = reply.field(w.result, result);
            if let Some(rate) = percent(&row.win_rate_pct) {
                reply = reply.field(w.win_rate, rate);
            }
            reply = reply.field(w.trades, row.trade_count.to_string());
        }
        for (n, raw) in decisions.iter().enumerate() {
            let record: Value = serde_json::from_str(raw.get()).unwrap_or_default();
            let (name, value) = decision_lines(&record);
            let at = record["ts"].as_i64().map(iso_string).unwrap_or_default();
            let heading = if n == 0 {
                format!("{}\n", w.last_decisions)
            } else {
                String::new()
            };
            reply = reply.field(format!("{heading}{name}"), format!("{at}\n{value}"));
        }
        Ok(reply)
    }

    async fn chart(
        &self,
        typed: String,
        timeframe: Timeframe,
        account: Option<String>,
    ) -> Result<Reply, ApiError> {
        let w = self.words;
        let name = typed.clone();
        let found = self
            .runtime
            .call(move |r| markets(r, &name, account.as_deref()));
        let mut found = found.await??;
        if found.len() > 1 {
            return Ok(Reply::refused(
                w.which_exchange,
                "refused: more than one fits",
            ));
        }
        let Some(market) = found.pop() else {
            let text = w.no_pair.replace("{}", &truncate(&typed, 60));
            return Ok(Reply::refused(text, "refused: nothing is called that"));
        };
        let Market {
            exchange,
            source,
            symbol,
            account,
        } = market;
        let other = (exchange != ExchangeId::okx()).then(|| exchange.clone());
        let candles = self
            .runtime
            .market_candles(other, source, &symbol, timeframe, CANDLES)
            .await?;
        let mut marks = Vec::new();
        if let Some(account) = &account {
            let id = account.id.clone();
            let read = self.runtime.call(move |r| {
                let fills = r.engine().store().list_fills(&id, FILLS);
                fills.map_err(|e| r.api_error(e))
            });
            for fill in read.await??.iter().filter(|fill| fill.symbol == symbol) {
                if let Ok(price) = fill.price.parse() {
                    marks.push(Mark {
                        ts: fill.ts,
                        price,
                        buy: fill.side == OrderSide::Buy,
                    });
                }
            }
        }
        let last = candles.last().map(|candle| candle.close.to_string());
        let [rise, fall] = [&self.wording.rise, &self.wording.fall].map(|hex| {
            let [_, red, green, blue] = color(hex).unwrap_or_default().to_be_bytes();
            [red, green, blue]
        });
        let drawn = tokio::task::spawn_blocking(move || {
            chart_png(&candles, timeframe.ms(), &marks, rise, fall)
        });
        let (Ok(Some(png)), Some(last)) = (drawn.await, last) else {
            return Ok(Reply::refused(w.no_candles, "refused: no candles"));
        };
        let timeframe = serde_json::to_value(timeframe).unwrap_or_default();
        let (timeframe, place) = (text(&timeframe), display_name(&exchange));
        let mut reply = Reply::new("🕯️", format!("{symbol} · {timeframe} · {place}"))
            .field(w.last, grouped(&last))
            .note(w.chart_note);
        if let Some(account) = &account {
            reply = reply.field(w.account, account_label(w, account));
        }
        // The same chart in the other timeframes, where its button value fits.
        let on = account
            .as_ref()
            .map_or(String::new(), |a| format!(" {}", a.id));
        reply.buttons = CHART_TIMEFRAMES
            .iter()
            .filter(|other| **other != timeframe)
            .map(|other| Button {
                label: (*other).into(),
                value: format!("chart:{symbol} {other}{on}"),
            })
            .filter(|button| button.value.len() <= BUTTON_VALUE_MAX)
            .collect();
        reply.image = Some(base64::engine::general_purpose::STANDARD.encode(png));
        Ok(reply)
    }

    async fn signals(&self) -> Result<Reply, ApiError> {
        let w = self.words;
        let read = self
            .runtime
            .call(|r| Ok::<_, ApiError>((r.waiting_signals()?, r.chat_accounts()?)));
        let (signals, accounts) = read.await??;
        let mut reply = Reply::new("💡", w.signals);
        if signals.is_empty() {
            return Ok(reply.note(w.no_signals));
        }
        for signal in &signals {
            let id = text(&signal["id"]);
            let short: String = id
                .trim_start_matches(SIGNAL_PREFIX)
                .chars()
                .take(SIGNAL_SHOWN)
                .collect();
            let account = accounts.iter().find(|a| signal["accountId"] == *a.id);
            let decision = &signal["decision"];
            let mut lines = vec![format!(
                "{} · {}",
                text(&signal["agentName"]),
                account.map_or_else(String::new, |a| account_label(w, a))
            )];
            if let Some(at) = signal["signalExpiresAt"].as_i64() {
                lines.push(format!("{}: {}", w.expires, iso_string(at)));
            }
            lines.push(truncate(&text(&decision["reason"]), 300));
            let name = format!(
                "{short} · {} {}",
                text(&decision["action"]),
                text(&signal["symbol"])
            );
            reply = reply.field(name, lines.join("\n"));
        }
        Ok(reply)
    }
}

/// Where a chart comes from.
struct Market {
    exchange: ExchangeId,
    source: DataSource,
    symbol: String,
    /// The account whose fills it marks.
    account: Option<PaperAccount>,
}

/// The markets that have `symbol`, with or without `USDT`: the account's, or the live ones of
/// every account's exchange.
fn markets(r: &Runtime, symbol: &str, account: Option<&str>) -> Result<Vec<Market>, ApiError> {
    let mut places = Vec::new();
    if let Some(id) = account {
        let account = r.require_account(id)?;
        places.push((account.market(), account.source, Some(account)));
    } else {
        for account in r.chat_accounts()? {
            let place = (account.market(), DataSource::Live, None);
            if !places.contains(&place) {
                places.push(place);
            }
        }
    }
    let lists = |exchange: &ExchangeId, symbol: &str| {
        if *exchange == ExchangeId::okx() {
            r.offers(symbol)
        } else {
            let registry = r.contract_registry(exchange);
            registry.is_some_and(|registry| registry.get(symbol).is_some())
        }
    };
    Ok(fitting(&places, symbol, lists))
}

/// The `places` that list `symbol` as typed, or else those that list it with `USDT`.
fn fitting(
    places: &[(ExchangeId, DataSource, Option<PaperAccount>)],
    symbol: &str,
    lists: impl Fn(&ExchangeId, &str) -> bool,
) -> Vec<Market> {
    let on = |symbol: &str| -> Vec<Market> {
        places
            .iter()
            .filter(|(exchange, ..)| lists(exchange, symbol))
            .map(|(exchange, source, account)| Market {
                exchange: exchange.clone(),
                source: *source,
                symbol: symbol.to_string(),
                account: account.clone(),
            })
            .collect()
    };
    let exact = on(symbol);
    if exact.is_empty() {
        on(&format!("{symbol}USDT"))
    } else {
        exact
    }
}

/// An agent's status as the API names it, and why.
fn state(agent: &Agent) -> String {
    match &agent.status_detail {
        Some(why) => format!("{}: {}", agent.status, truncate(why, 200)),
        None => agent.status.clone(),
    }
}

/// An amount to the cent; as it came when it is not a number.
fn money(amount: &str) -> String {
    match Dec::parse(amount) {
        Ok(amount) => {
            let rounded = amount.to_decimal_places(2);
            if rounded.is_zero() {
                "0".into()
            } else {
                grouped(&rounded.to_fixed())
            }
        }
        Err(_) => amount.to_string(),
    }
}

/// A gain with its `+`, or a loss.
pub(super) fn signed(amount: &str) -> String {
    let shown = money(amount);
    let gain = Dec::parse(amount).is_ok_and(|amount| !amount.is_negative());
    if gain && shown != "0" {
        format!("+{shown}")
    } else {
        shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_are_signed_and_to_the_cent() {
        for (amount, shown) in [
            ("1234.567", "+1,234.57"),
            ("-1234.5", "-1,234.5"),
            ("0", "0"),
            ("-0.001", "0"),
            ("0.004", "0"),
        ] {
            assert_eq!(signed(amount), shown, "{amount}");
        }
        assert_eq!(money("10000"), "10,000");
    }

    #[test]
    fn a_pair_on_two_exchanges_is_found_on_both() {
        let place = |name| (ExchangeId::new(name).unwrap(), DataSource::Live, None);
        let places = [place("okx"), place("bybit")];
        let lists = |exchange: &ExchangeId, symbol: &str| match symbol {
            "BTCUSDT" => true,
            "ETHUSDT" => exchange.as_str() == "bybit",
            _ => false,
        };
        let found = |symbol| -> Vec<(String, String)> {
            fitting(&places, symbol, lists)
                .into_iter()
                .map(|market| (market.exchange.as_str().to_string(), market.symbol))
                .collect()
        };
        assert_eq!(found("BTC").len(), 2);
        assert_eq!(found("ETHUSDT"), [("bybit".into(), "ETHUSDT".into())]);
        assert!(found("SOL").is_empty());
    }
}
