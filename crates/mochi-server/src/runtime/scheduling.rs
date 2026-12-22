//! Replay batches are a state machine: advance one bar, await its agents, then advance again.
//! Neither pending futures nor idle waiters retain a RuntimeHandle.
use super::{lock, Runtime, RuntimeHandle};
use crate::error::ApiError;
use mochi_domain::{DataSource, ExchangeId, Quote, ServerEvent, Topic};
use mochi_store::rows;
use tokio::sync::oneshot;

pub(super) struct ReplayRequest {
    steps: u32,
    reply: Option<oneshot::Sender<Result<(), ApiError>>>,
}
pub(super) struct ReplayBatch {
    request: ReplayRequest,
    /// The step's quotes, each with its market.
    quotes: Vec<(ExchangeId, Quote)>,
    waiting: bool,
}
impl RuntimeHandle {
    /// An observational barrier only; ownership mutations must run inside the idle transition.
    pub async fn wait_replay_idle(&self) -> Result<(), ApiError> {
        let (reply, done) = oneshot::channel();
        self.call(move |r| {
            if r.replay_batch.is_none() && r.replay_queue.is_empty() && !r.replay_busy() {
                let _ = reply.send(());
            } else {
                r.replay_idle.push(reply);
            }
        })
        .await?;
        done.await.map_err(|_| self.reply_error())
    }
}
impl Runtime {
    pub(super) fn queue_replay(
        &mut self,
        steps: u32,
        reply: Option<oneshot::Sender<Result<(), ApiError>>>,
    ) {
        // Steps move the cursor of bars about to be replaced, as playing would.
        if self.replay_download.is_some() {
            if let Some(reply) = reply {
                let _ = reply.send(Err(ApiError::conflict(
                    "Wait for the replay download to finish before stepping",
                )));
            }
            return;
        }
        self.replay_queue.push_back(ReplayRequest { steps, reply });
    }
    pub(super) fn on_replay_tick(&mut self) {
        if let Some(steps) = self.clock.on_tick() {
            self.queue_replay(steps, None);
        }
    }
    fn replay_busy(&self) -> bool {
        self.agents.active.keys().any(|id| {
            rows::get_agent(self.connection(), id)
                .ok()
                .flatten()
                .is_some_and(|a| {
                    self.require_account(&a.account_id)
                        .is_ok_and(|a| a.source == DataSource::Replay)
                })
        })
    }
    pub(super) fn pump_replay(&mut self) {
        loop {
            if self.replay_batch.is_none() {
                let Some(request) = self.replay_queue.pop_front() else {
                    if self.replay_busy() {
                        return;
                    }
                    for done in self.replay_idle.drain(..) {
                        let _ = done.send(());
                    }
                    return;
                };
                self.clock.begin_batch();
                self.signal_raised = false;
                self.replay_batch = Some(ReplayBatch {
                    request,
                    quotes: Vec::new(),
                    waiting: false,
                });
            }
            if self.replay_busy() {
                return;
            }
            let mut batch = self.replay_batch.take().unwrap();
            let result = (|| -> Result<bool, ApiError> {
                if batch.waiting {
                    let now = lock(&self.replay).now();
                    if now - self.last_replay_equity_at >= super::REPLAY_EQUITY_EVERY_MS {
                        self.last_replay_equity_at = now;
                        self.record_equity(DataSource::Replay)
                            .map_err(|e| self.api_error(e))?;
                        self.invalidate(&[Topic::Arena, Topic::Accounts]);
                    }
                    batch.waiting = false;
                }
                if batch.request.steps == 0 || self.signal_raised {
                    return Ok(false);
                }
                let next = lock(&self.replay).step_markets();
                if next.is_empty() {
                    return Ok(false);
                }
                batch.quotes = next;
                // A pair removed since the bars were loaded: the engine knows no spec for it, and
                // would stop the whole replay over a quote nobody needs.
                batch.quotes.retain(|(market, quote)| {
                    if *market == ExchangeId::okx() {
                        return self.has_instrument(&quote.symbol);
                    }
                    let registry = self.engine.market_instruments(market);
                    registry.is_some_and(|registry| registry.get(&quote.symbol).is_some())
                });
                batch.request.steps -= 1;
                for (market, quote) in &batch.quotes {
                    let result = self.engine.on_market_quote(market, quote);
                    self.handle_engine_events();
                    result.map_err(|e| self.api_error(e))?;
                }
                self.tick_agents(DataSource::Replay)?;
                batch.waiting = true;
                Ok(true)
            })();
            let processing = match result {
                Ok(true) => {
                    self.replay_batch = Some(batch);
                    continue;
                }
                Ok(false) => Ok(()),
                Err(e) => {
                    self.stop_replay_with(e.message());
                    Err(e)
                }
            };
            let position = lock(&self.replay).position() as i64;
            let persisted = self.save_cursor(self.replay_window, position);
            if let Err(e) = &persisted {
                self.stop_replay_with(e.message());
            }
            // Another exchange's replay quote goes with its exchange, so the web app never takes
            // it for OKX's.
            for (market, quote) in batch.quotes {
                let exchange = (market != ExchangeId::okx()).then_some(market);
                self.emit(ServerEvent::Quote { quote, exchange });
            }
            if lock(&self.replay).at_end() {
                self.set_playing(false);
            }
            self.emit(ServerEvent::Replay {
                state: self.replay_state(),
            });
            self.invalidate(&[Topic::Accounts, Topic::Positions]);
            self.clock.end_batch();
            if let Some(reply) = batch.request.reply {
                let _ = reply.send(processing.and(persisted));
            }
        }
    }
}
