//! Where each outside notification goes: for every event, the desktop launcher, the Discord
//! webhook, the Telegram chat and each place an integration plugin can post to get it off, on, or
//! on with a ping.
//!
//! Until the owner saves a routing, the old per-event switches (`notifications.events`) decide:
//! an event switched on goes to every destination unpinged, as it did before routing existed.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::notify::{NotifyEvents, NotifyKind};
use crate::error::ApiError;

pub const NOTIFY_ROUTING_SETTING: &str = "notifications.routing";
/// User ids pinged per platform, at most.
const PING_MAX: usize = 10;
/// Discord snowflakes and Telegram user ids both fit in 20 decimal digits.
const ID_DIGITS_MAX: usize = 20;
/// A plugin id and a destination id are at most this long.
const KEY_PART_MAX: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    Off,
    On,
    /// In a group or channel, mention the platform's ping list; in a private chat, ring.
    Ping,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventRoute {
    /// Only off or on: the launcher's notifications have no one to ping.
    pub desktop: Delivery,
    pub discord: Delivery,
    pub telegram: Delivery,
    /// The integration plugins' destinations, by `<plugin id>/<destination id>`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub plugins: BTreeMap<String, Delivery>,
}

/// The plugin id and the destination id in a route's key.
pub fn plugin_key(key: &str) -> Option<(&str, &str)> {
    let usable = |id: &str| {
        !id.is_empty() && id.len() <= KEY_PART_MAX && id.bytes().all(|b| b.is_ascii_graphic())
    };
    key.split_once('/')
        .filter(|(plugin, destination)| usable(plugin) && usable(destination))
}

impl EventRoute {
    const fn all(delivery: Delivery) -> Self {
        EventRoute {
            desktop: delivery,
            discord: delivery,
            telegram: delivery,
            plugins: BTreeMap::new(),
        }
    }

    pub fn is_off(&self) -> bool {
        [self.desktop, self.discord, self.telegram]
            .iter()
            .chain(self.plugins.values())
            .all(|delivery| *delivery == Delivery::Off)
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

    /// [`Self::from_legacy`] for the saved Telegram chat: a private chat rang for every alert
    /// before routing, and still does (a ping there is only a sound).
    pub fn from_legacy_for(events: Option<NotifyEvents>, telegram_private: bool) -> NotifyRouting {
        let mut routing = NotifyRouting::from_legacy(events);
        if telegram_private {
            for route in routing.routes_mut() {
                if route.telegram == Delivery::On {
                    route.telegram = Delivery::Ping;
                }
            }
        }
        routing
    }

    /// The routing as saved. An event missing from it (added since) is off, and a field this
    /// version does not know (written by a newer one) is ignored. It is checked as on saving,
    /// except that a Telegram ping needs no ids: the chat may have changed or not be readable yet,
    /// and such a ping then just sends. `None` when it is not a routing at all.
    pub fn from_stored(value: serde_json::Value) -> Option<NotifyRouting> {
        let serde_json::Value::Object(stored) = value else {
            return None;
        };
        let mut base = serde_json::to_value(NotifyRouting::all_off()).ok()?;
        let fields = base.as_object_mut()?;
        for (key, value) in stored {
            if let Some(field) = fields.get_mut(&key) {
                *field = without_bad_plugins(value);
            }
        }
        let routing: NotifyRouting = serde_json::from_value(base).ok()?;
        routing.validate(true).ok()
    }

    fn all_off() -> NotifyRouting {
        let off = || EventRoute::all(Delivery::Off);
        NotifyRouting {
            agent_paused: off(),
            sync_lost: off(),
            reconnect_failed: off(),
            position_changed: off(),
            signal_new: off(),
            ip_refused: off(),
            ping_discord: Vec::new(),
            ping_telegram: Vec::new(),
            lookup_public_ip: false,
        }
    }

    fn routes_mut(&mut self) -> [&mut EventRoute; 6] {
        [
            &mut self.agent_paused,
            &mut self.sync_lost,
            &mut self.reconnect_failed,
            &mut self.position_changed,
            &mut self.signal_new,
            &mut self.ip_refused,
        ]
    }

    pub fn route(&self, kind: NotifyKind) -> &EventRoute {
        match kind {
            NotifyKind::AgentPaused => &self.agent_paused,
            NotifyKind::SyncLost => &self.sync_lost,
            NotifyKind::ReconnectFailed => &self.reconnect_failed,
            NotifyKind::PositionChanged => &self.position_changed,
            NotifyKind::SignalNew => &self.signal_new,
            NotifyKind::IpRefused => &self.ip_refused,
        }
    }

    pub fn routes(&self) -> [&EventRoute; 6] {
        [
            &self.agent_paused,
            &self.sync_lost,
            &self.reconnect_failed,
            &self.position_changed,
            &self.signal_new,
            &self.ip_refused,
        ]
    }

    /// Without any route to a destination of `plugin`, which was removed.
    pub fn without_plugin(mut self, plugin: &str) -> NotifyRouting {
        for route in self.routes_mut() {
            route
                .plugins
                .retain(|key, _| plugin_key(key).is_some_and(|(id, _)| id != plugin));
        }
        self
    }

    /// Refuses a routing that could not be carried out. `telegram_ping_without_ids`: a Telegram
    /// ping needs no ids, because the chat is private (where a ping rings rather than mentions)
    /// or there is no Telegram chat to ping in.
    pub fn validate(mut self, telegram_ping_without_ids: bool) -> Result<NotifyRouting, ApiError> {
        check_ids("Discord", &self.ping_discord)?;
        check_ids("Telegram", &self.ping_telegram)?;
        let routes = self.routes();
        if routes.iter().any(|r| r.desktop == Delivery::Ping) {
            return Err(ApiError::bad_request(
                "Desktop notifications can only be on or off",
            ));
        }
        if self.ping_discord.is_empty() && routes.iter().any(|r| r.discord == Delivery::Ping) {
            return Err(ApiError::bad_request("Add a Discord user id to ping first"));
        }
        if !telegram_ping_without_ids
            && self.ping_telegram.is_empty()
            && routes.iter().any(|r| r.telegram == Delivery::Ping)
        {
            return Err(ApiError::bad_request(
                "Add a Telegram user id to ping first",
            ));
        }
        if routes
            .iter()
            .any(|route| route.plugins.keys().any(|key| plugin_key(key).is_none()))
        {
            return Err(ApiError::bad_request(
                "That is not a place a plugin can post to",
            ));
        }
        // Off is the same as not listed, and is not kept.
        for route in self.routes_mut() {
            route
                .plugins
                .retain(|_, delivery| *delivery != Delivery::Off);
        }
        Ok(self)
    }
}

/// A stored event's route without the plugin routes that cannot be used, so one of them never
/// costs the owner the rest of the routing.
fn without_bad_plugins(mut value: serde_json::Value) -> serde_json::Value {
    let Some(route) = value.as_object_mut() else {
        return value;
    };
    match route.get_mut("plugins") {
        Some(serde_json::Value::Object(plugins)) => plugins.retain(|key, delivery| {
            plugin_key(key).is_some() && Delivery::deserialize(&*delivery).is_ok()
        }),
        Some(_) => {
            route.remove("plugins");
        }
        None => {}
    }
    value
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
        plugins: BTreeMap::new(),
    };
    const OFF: EventRoute = EventRoute {
        desktop: Delivery::Off,
        discord: Delivery::Off,
        telegram: Delivery::Off,
        plugins: BTreeMap::new(),
    };

    /// Without plugins a routing is stored and read exactly as before there were any.
    #[test]
    fn a_routing_without_plugins_is_stored_as_before() {
        let mut routing = NotifyRouting::from_legacy(None);
        let event = r#"{"desktop":"on","discord":"on","telegram":"on"}"#;
        let expected = format!(
            concat!(
                r#"{{"agentPaused":{0},"syncLost":{0},"reconnectFailed":{0},"#,
                r#""positionChanged":{0},"signalNew":{0},"ipRefused":{0},"#,
                r#""pingDiscord":[],"pingTelegram":[],"lookupPublicIp":false}}"#
            ),
            event
        );
        assert_eq!(serde_json::to_string(&routing).unwrap(), expected);
        // Nor does one switched off again leave a trace.
        routing
            .sync_lost
            .plugins
            .insert("acme/c1".into(), Delivery::Off);
        let saved = routing.validate(true).unwrap();
        assert_eq!(serde_json::to_string(&saved).unwrap(), expected);
    }

    #[test]
    fn only_a_plugin_route_is_not_off() {
        let mut route = OFF;
        route.plugins.insert("acme/c1".into(), Delivery::Off);
        assert!(route.is_off());
        route.plugins.insert("acme/c1".into(), Delivery::On);
        assert!(!route.is_off());
    }

    /// A plugin route that cannot be used is dropped from what was stored, not a reason to drop
    /// the whole routing; saved, it is refused.
    #[test]
    fn malformed_plugin_routes_are_dropped() {
        let mut value = serde_json::to_value(NotifyRouting::from_legacy(None)).unwrap();
        value["syncLost"]["plugins"] = serde_json::json!({
            "acme/c1": "ping", "acme": "on", "acme/a b": "on", "/c1": "on", "acme/c2": "loud"
        });
        value["ipRefused"]["plugins"] = 7.into();
        let read = NotifyRouting::from_stored(value).unwrap();
        let kept = BTreeMap::from([("acme/c1".to_string(), Delivery::Ping)]);
        assert_eq!(read.sync_lost.plugins, kept);
        assert_eq!(read.ip_refused, ON);
        let mut bad = read.clone();
        bad.sync_lost.plugins.insert("acme".into(), Delivery::On);
        assert!(bad.validate(true).is_err());
    }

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
            assert_eq!(*r.route(kind), ON);
        }
    }

    /// A routing saved with a private Telegram chat stays as saved when the chat changes or is
    /// not readable yet: a Telegram ping without ids then just sends, never resets the routing.
    #[test]
    fn stored_telegram_ping_without_ids_survives_a_group_chat() {
        let mut saved = NotifyRouting::from_legacy(None);
        saved.sync_lost.telegram = Delivery::Ping;
        saved.agent_paused = OFF;
        let read = NotifyRouting::from_stored(serde_json::to_value(&saved).unwrap());
        assert_eq!(read, Some(saved));
    }

    /// A routing saved before an event existed reads with that event off, and a field this
    /// version does not know (saved by a newer one) is ignored, not a reason to drop the routing.
    #[test]
    fn stored_routing_survives_new_and_unknown_events() {
        let mut value = serde_json::to_value(NotifyRouting::from_legacy(None)).unwrap();
        let object = value.as_object_mut().unwrap();
        object.remove("signalNew");
        object.insert("futureEvent".into(), serde_json::json!({ "desktop": "on" }));
        let read = NotifyRouting::from_stored(value).unwrap();
        assert_eq!(read.signal_new, OFF);
        assert_eq!(read.sync_lost, ON);
        // What could only be written past validation is still refused.
        let mut bad = serde_json::to_value(NotifyRouting::from_legacy(None)).unwrap();
        bad["syncLost"]["desktop"] = "ping".into();
        assert_eq!(NotifyRouting::from_stored(bad), None);
        assert_eq!(NotifyRouting::from_stored(serde_json::json!("x")), None);
    }

    /// An owner whose bot writes to them privately heard every alert ring before routing: the
    /// legacy routing keeps that, as a ping (which needs no ids there).
    #[test]
    fn legacy_private_telegram_still_rings() {
        let legacy = NotifyEvents {
            agent_paused: true,
            sync_lost: false,
            reconnect_failed: true,
            position_changed: false,
        };
        let r = NotifyRouting::from_legacy_for(Some(legacy), true);
        assert_eq!(r.agent_paused.telegram, Delivery::Ping);
        assert_eq!(r.agent_paused.discord, Delivery::On);
        assert_eq!(r.agent_paused.desktop, Delivery::On);
        assert_eq!(r.sync_lost, OFF);
        assert!(r.clone().validate(true).is_ok());
        assert_eq!(
            NotifyRouting::from_legacy_for(Some(legacy), false),
            NotifyRouting::from_legacy(Some(legacy))
        );
        assert_eq!(
            NotifyRouting::from_legacy_for(None, true)
                .signal_new
                .telegram,
            Delivery::Ping
        );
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
