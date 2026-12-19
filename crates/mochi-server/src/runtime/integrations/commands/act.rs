//! Commands that only lower risk. They run at once, as their buttons in the app do.

use super::parse::Command;
use super::reply::Reply;
use super::Asked;
use crate::error::ApiError;

impl Asked<'_> {
    pub(super) async fn act(&self, command: Command) -> Result<Reply, ApiError> {
        let w = self.words;
        match command {
            Command::Pause { agent } => {
                let paused = self.runtime.call(move |r| {
                    let name = r.api_agent(&agent)?.name;
                    r.pause_agent(&agent, Some("Paused from chat".into()))?;
                    Ok::<_, ApiError>(name)
                });
                let name = paused.await??;
                Ok(Reply::new("⏸️", w.paused.replace("{}", &name)))
            }
            Command::StopAll => {
                let stopped = self.runtime.call(|r| r.stop_everything()).await??;
                Ok(Reply::new("⏹️", w.stopped_all).field(w.stopped_agents, stopped.to_string()))
            }
            Command::Disarm { account } => {
                let disarmed = self.runtime.call(move |r| {
                    r.disarm_account(&account)?;
                    let account = r.require_account(&account)?;
                    if !account.venue.is_live() {
                        return Err(ApiError::bad_request(
                            "Only a real account is armed or disarmed. To stop trading on this one, pause its agents.",
                        ));
                    }
                    Ok(account.name)
                });
                let name = disarmed.await??;
                Ok(Reply::new("🔒", w.disarmed.replace("{}", &name)))
            }
            Command::Dismiss { signal } => {
                let dismissed = self.runtime.call(move |r| {
                    r.api_signal(&signal)?;
                    r.dismiss_signal(&signal)
                });
                dismissed.await??;
                Ok(Reply::new("🗑️", w.dismissed))
            }
            _ => unreachable!("not a command of this permission"),
        }
    }
}
