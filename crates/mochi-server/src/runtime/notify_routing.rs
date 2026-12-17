//! Where each outside notification goes: for every event, the desktop launcher, the Discord
//! webhook and the Telegram chat each get it off, on, or on with a ping.
//!
//! Until the owner saves a routing, the old per-event switches (`notifications.events`) decide:
//! an event switched on goes to every destination unpinged, as it did before routing existed.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::notify::{NotifyEvents, NotifyKind};
use crate::error::ApiError;

pub const NOTIFY_ROUTING_SETTING: &str = "notifications.routing";
/// User ids pinged per platform, at most.
const PING_MAX: usize = 10;
/// Discord snowflakes and Telegram user ids both fit in 20 decimal digits.
const ID_DIGITS_MAX: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    Off,
    On,
    /// In a group or channel, mention the platform's ping list; in a private chat, ring.
    Ping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventRoute {
    /// Only off or on: the launcher's notifications have no one to ping.
    pub desktop: Delivery,
    pub discord: Delivery,
    pub telegram: Delivery,
}

impl EventRoute {
    const fn all(delivery: Delivery) -> Self {
        EventRoute {
            desktop: delivery,
            discord: delivery,
            telegram: delivery,
        }
    }

    pub fn is_off(&self) -> bool {
        *self == EventRoute::all(Delivery::Off)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NotifyRouting {
    pub agent_paused: EventRoute,
    pub sync_lost: EventRoute,
    pub reconnect_failed: EventRoute,
    pub position_changed: EventRoute,
    pub signal_new: EventRoute,
    pub ip_refused: EventRoute,
    /// Discord user ids a ping mentions.
    pub ping_discord: Vec<String>,
    /// Telegram user ids a ping mentions in a group.
    pub ping_telegram: Vec<String>,
    /// When an exchange refuses the key's IP without saying which, ask a public service.
    pub lookup_public_ip: bool,
}

impl NotifyRouting {
    /// The routing the old switches stand for. With switches saved, the events added since stay
    /// off, so an existing setup sends exactly what it sent; with none saved, everything is on.
    pub fn from_legacy(events: Option<NotifyEvents>) -> NotifyRouting {
        let route = |on: bool| EventRoute::all(if on { Delivery::On } else { Delivery::Off });
        let (legacy, new_events_on) = match events {
            Some(events) => (events, false),
            None => (NotifyEvents::default(), true),
        };
        NotifyRouting {
            agent_paused: route(legacy.agent_paused),
            sync_lost: route(legacy.sync_lost),
            reconnect_failed: route(legacy.reconnect_failed),
            position_changed: route(legacy.position_changed),
            signal_new: route(new_events_on),
            ip_refused: route(new_events_on),
            ping_discord: Vec::new(),
            ping_telegram: Vec::new(),
            lookup_public_ip: false,
        }
    }

    pub fn route(&self, kind: NotifyKind) -> EventRoute {
        match kind {
            NotifyKind::AgentPaused => self.agent_paused,
            NotifyKind::SyncLost => self.sync_lost,
            NotifyKind::ReconnectFailed => self.reconnect_failed,
            NotifyKind::PositionChanged => self.position_changed,
            NotifyKind::SignalNew => self.signal_new,
            NotifyKind::IpRefused => self.ip_refused,
        }
    }

    fn routes(&self) -> [EventRoute; 6] {
        [
            self.agent_paused,
            self.sync_lost,
            self.reconnect_failed,
            self.position_changed,
            self.signal_new,
            self.ip_refused,
        ]
    }

    /// Refuses a routing that could not be carried out. `telegram_private`: the saved Telegram
    /// chat is a private one, where a ping rings rather than mentions, so needs no ids.
    pub fn validate(self, telegram_private: bool) -> Result<NotifyRouting, ApiError> {
        check_ids("Discord", &self.ping_discord)?;
        check_ids("Telegram", &self.ping_telegram)?;
        let routes = self.routes();
        if routes.iter().any(|r| r.desktop == Delivery::Ping) {
            return Err(ApiError::bad_request(
                "Desktop notifications can only be on or off",
            ));
        }
        if self.ping_discord.is_empty() && routes.iter().any(|r| r.discord == Delivery::Ping) {
            return Err(ApiError::bad_request(
                "Add a Discord user id to ping first",
            ));
        }
        if !telegram_private
            && self.ping_telegram.is_empty()
            && routes.iter().any(|r| r.telegram == Delivery::Ping)
        {
            return Err(ApiError::bad_request(
                "Add a Telegram user id to ping first",
            ));
        }
        Ok(self)
    }
}

fn check_ids(platform: &str, ids: &[String]) -> Result<(), ApiError> {
    if ids.len() > PING_MAX {
        return Err(ApiError::bad_request(format!(
            "Ping at most {PING_MAX} {platform} users"
        )));
    }
    let well_formed = |id: &String| {
        !id.is_empty() && id.len() <= ID_DIGITS_MAX && id.bytes().all(|b| b.is_ascii_digit())
    };
    if !ids.iter().all(well_formed) {
        return Err(ApiError::bad_request(format!(
            "A {platform} user id is a number"
        )));
    }
    if ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
        return Err(ApiError::bad_request(format!(
            "A {platform} user id is listed twice"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::notify::{NotifyEvents, NotifyKind};

    const ON: EventRoute = EventRoute {
        desktop: Delivery::On,
        discord: Delivery::On,
        telegram: Delivery::On,
    };
    const OFF: EventRoute = EventRoute {
        desktop: Delivery::Off,
        discord: Delivery::Off,
        telegram: Delivery::Off,
    };

    #[test]
    fn legacy_events_map_to_routing() {
        let legacy = NotifyEvents {
            agent_paused: true,
            sync_lost: false,
            reconnect_failed: true,
            position_changed: false,
        };
        let r = NotifyRouting::from_legacy(Some(legacy));
        assert_eq!(r.agent_paused, ON);
        assert_eq!(r.sync_lost, OFF);
        assert_eq!(r.reconnect_failed, ON);
        assert_eq!(r.position_changed, OFF);
        // Saved legacy settings never start sending events that did not exist then.
        assert_eq!(r.signal_new, OFF);
        assert_eq!(r.ip_refused, OFF);
        assert!(r.ping_discord.is_empty() && r.ping_telegram.is_empty() && !r.lookup_public_ip);
    }

    #[test]
    fn nothing_saved_sends_everything_unpinged() {
        let r = NotifyRouting::from_legacy(None);
        for kind in [
            NotifyKind::AgentPaused,
            NotifyKind::SyncLost,
            NotifyKind::ReconnectFailed,
            NotifyKind::PositionChanged,
            NotifyKind::SignalNew,
            NotifyKind::IpRefused,
        ] {
            assert_eq!(r.route(kind), ON);
        }
    }

    #[test]
    fn validate_refuses_bad_routes() {
        let base = NotifyRouting::from_legacy(None);
        let mut desktop_ping = base.clone();
        desktop_ping.sync_lost.desktop = Delivery::Ping;
        assert!(desktop_ping.validate(false).is_err());
        let mut discord_ping_no_ids = base.clone();
        discord_ping_no_ids.sync_lost.discord = Delivery::Ping;
        assert!(discord_ping_no_ids.validate(false).is_err());
        let mut tg_group_ping_no_ids = base.clone();
        tg_group_ping_no_ids.sync_lost.telegram = Delivery::Ping;
        assert!(tg_group_ping_no_ids.clone().validate(false).is_err());
        // In a private chat a ping is only "with sound": no ids needed.
        assert!(tg_group_ping_no_ids.validate(true).is_ok());
        for bad in ["", "12a", "123456789012345678901", "-5"] {
            let mut r = base.clone();
            r.ping_discord = vec![bad.into()];
            assert!(r.validate(false).is_err(), "{bad:?}");
        }
        let mut dup = base.clone();
        dup.ping_telegram = vec!["7".into(), "7".into()];
        assert!(dup.validate(false).is_err());
        let mut eleven = base.clone();
        eleven.ping_discord = (1..=11).map(|n| n.to_string()).collect();
        assert!(eleven.validate(false).is_err());
        let mut fine = base.clone();
        fine.ping_discord = vec!["111".into()];
        fine.sync_lost.discord = Delivery::Ping;
        assert!(fine.validate(false).is_ok());
    }

    #[test]
    fn routing_json_is_camel_case_and_strict() {
        let json = serde_json::to_value(NotifyRouting::from_legacy(None)).unwrap();
        assert_eq!(json["syncLost"]["discord"], "on");
        assert!(json.get("pingDiscord").is_some() && json.get("lookupPublicIp").is_some());
        let mut extra = json.clone();
        extra["surprise"] = true.into();
        assert!(serde_json::from_value::<NotifyRouting>(extra).is_err());
    }
}
