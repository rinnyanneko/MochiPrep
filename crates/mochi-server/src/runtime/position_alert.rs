//! The alert that an exchange position opened, changed or closed, or that an exit its entry asked
//! for could not be placed. A sync only sees that a position
//! is gone, so what it made is read from the exchange before the alert of a close is sent. The
//! alert goes out once, with the result or, when the exchange does not give one, without it.

use std::sync::Arc;
use std::time::Duration;

use mochi_exchange::engine::{
    DroppedExit, EngineError, ExchangeEngine, ExitLeg, GonePosition, PositionClose,
};

use super::execution::WeakRuntimeHandle;
use super::notify::{position_changes, positions_seen, NotifyKind};
use super::notify_message::{Message, PositionChange};
use super::{unix_ms, Runtime};

/// The wait before each look for what a closed position made. An exchange may write its record a
/// little after the close; an alert that never comes would be worse than one without a result.
pub(super) const LOOKUPS: [Duration; 6] = [
    Duration::ZERO,
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(3),
    Duration::from_secs(5),
    Duration::from_secs(8),
];

/// What the alerts of one sync share.
struct About {
    account: String,
    exchange: String,
    /// When the sync saw the change: an alert that waited still says when it happened.
    at: i64,
}

/// An alert waiting for the result.
struct Waiting {
    symbol: String,
    change: PositionChange,
    gone: GonePosition,
}

impl PositionChange {
    /// The position that ended, if one did and the exchange's records can be searched for it.
    fn gone(&self, symbol: &str) -> Option<GonePosition> {
        let (PositionChange::Closed(was) | PositionChange::Flipped { was, .. }) = self else {
            return None;
        };
        let result = was.result.clone().filter(|r| r.symbol == symbol)?;
        GonePosition::new(was.side, was.quantity.clone(), *result)
    }
}

impl Runtime {
    /// Tells the owner's channels what changed in the account's positions since the last good
    /// sync. The first sync of a session only records them: they were not opened just now.
    pub(super) fn notify_position_changes(
        &mut self,
        account_id: &str,
        engine: &Arc<ExchangeEngine>,
    ) {
        let (positions, results) = engine.positions_and_results();
        let current = positions_seen(&positions, &results);
        let Some(session) = self.exchanges.get_mut(account_id) else {
            return;
        };
        let Some(before) = session.positions_seen.replace(current.clone()) else {
            return;
        };
        let changes = position_changes(&before, &current);
        // Nobody to tell: nothing is read for it either.
        if changes.is_empty() || !self.notify_routing().wants(NotifyKind::PositionChanged) {
            return;
        }
        let about = About {
            account: self.account_name(account_id),
            exchange: self.exchange_name_of(account_id),
            at: unix_ms(),
        };
        let mut waiting = Vec::new();
        for (symbol, change) in changes {
            match change.gone(&symbol) {
                Some(gone) => waiting.push(Waiting {
                    symbol,
                    change,
                    gone,
                }),
                None => self.send_position_change(&about, &symbol, &change, None),
            }
        }
        if waiting.is_empty() {
            return;
        }
        let Some(handle) = self.handle.clone() else {
            return self.send_waiting(&about, waiting.into_iter().map(|w| (w, None)).collect());
        };
        let waits = self.notifier.close_lookups.clone();
        let waits = waits.unwrap_or_else(|| LOOKUPS.to_vec());
        tokio::spawn(look_up(handle, engine.clone(), about, waiting, waits));
    }

    /// Tells the owner's channels which exits came with an entry and were given up, so that a
    /// position with less protection than was asked for does not go unseen. Those of one entry
    /// that failed for the same reason share a message.
    pub(super) fn notify_dropped_exits(&mut self, account_id: &str, engine: &ExchangeEngine) {
        let mut groups: Vec<(DroppedExit, Vec<ExitLeg>)> = Vec::new();
        for dropped in engine.take_dropped_exits() {
            let group = groups.iter_mut().find(|(first, _)| {
                (&first.symbol, first.side, &first.entry_price, &first.reason)
                    == (
                        &dropped.symbol,
                        dropped.side,
                        &dropped.entry_price,
                        &dropped.reason,
                    )
            });
            match group {
                Some((_, exits)) => exits.push(dropped.exit),
                None => {
                    let exits = vec![dropped.exit];
                    groups.push((dropped, exits));
                }
            }
        }
        if groups.is_empty() {
            return;
        }
        let account = self.account_name(account_id);
        let exchange = self.exchange_name_of(account_id);
        for (mut dropped, exits) in groups {
            let stop = engine.stop_loss_of(&dropped.symbol, dropped.side);
            // It may be the exchange's own words.
            dropped.reason = self.redact(&dropped.reason);
            self.notify(NotifyKind::PositionChanged, |words, at| {
                Message::exits_dropped(
                    words,
                    (&account, &exchange),
                    &dropped,
                    &exits,
                    stop.as_deref(),
                    at,
                )
            });
        }
    }

    fn send_waiting(&mut self, about: &About, ready: Vec<(Waiting, Option<PositionClose>)>) {
        for (waited, close) in &ready {
            self.send_position_change(about, &waited.symbol, &waited.change, close.as_ref());
        }
    }

    fn send_position_change(
        &mut self,
        about: &About,
        symbol: &str,
        change: &PositionChange,
        close: Option<&PositionClose>,
    ) {
        self.notify(NotifyKind::PositionChanged, |words, _| {
            Message::position(
                words,
                &about.account,
                &about.exchange,
                symbol,
                change,
                close,
                about.at,
            )
        });
    }
}

/// Looks for what each closed position made, and sends its alert as soon as that is known. It
/// holds up neither the runtime nor a sync, and those still unknown at the end are sent as they are.
async fn look_up(
    runtime: WeakRuntimeHandle,
    engine: Arc<ExchangeEngine>,
    about: About,
    mut waiting: Vec<Waiting>,
    waits: Vec<Duration>,
) {
    let about = Arc::new(about);
    let send = async |ready: Vec<(Waiting, Option<PositionClose>)>| {
        // Upgraded only now: a lookup under way does not hold the runtime up.
        if let Some(handle) = runtime.upgrade() {
            let about = about.clone();
            let _ = handle.call(move |r| r.send_waiting(&about, ready)).await;
        }
    };
    for wait in waits {
        tokio::time::sleep(wait).await;
        if runtime.upgrade().is_none() {
            return;
        }
        let gone: Vec<_> = waiting.iter().map(|w| w.gone.clone()).collect();
        let closes = match engine.closes(&gone).await {
            Ok(closes) => closes,
            // The owner disconnected the account, or connected it anew.
            Err(EngineError::SessionRetired) => break,
            // A failed read is only one look that found nothing.
            Err(_) => continue,
        };
        let (known, unknown): (Vec<_>, Vec<_>) = waiting
            .into_iter()
            .zip(closes)
            .partition(|(_, close)| close.is_some());
        waiting = unknown.into_iter().map(|(waited, _)| waited).collect();
        if !known.is_empty() {
            send(known).await;
        }
        if waiting.is_empty() {
            return;
        }
    }
    send(waiting.into_iter().map(|waited| (waited, None)).collect()).await;
}
