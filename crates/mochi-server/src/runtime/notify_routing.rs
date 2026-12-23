//! Where each outside notification goes: for every event, the desktop launcher, the Discord
//! webhook and each place an integration plugin can post to (Telegram among them) get it off, on,
//! or on with a ping.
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
/// Discord snowflakes fit in 20 decimal digits.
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
            plugins: BTreeMap::new(),
        }
    }

    pub fn is_off(&self) -> bool {
        [self.desktop, self.discord]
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
    /// When an exchange refuses the key's IP without saying which, ask a public service.
    pub lookup_public_ip: bool,
    /// The events the RSS feed gets, empty while it is off. Not a field of each event: an older
    /// version refuses a whole routing over one it does not know there, and ignores one here.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub rss: BTreeSet<NotifyKind>,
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
            lookup_public_ip: false,
            rss: BTreeSet::new(),
        }
    }

    /// The routing as saved. An event missing from it (added since) is off, and a field this
    /// version does not know (written by a newer one, or the built-in Telegram chat an older one
    /// had) is ignored. It is checked as on saving. `None` when it is not a routing at all.
    pub fn from_stored(value: serde_json::Value) -> Option<NotifyRouting> {
        let serde_json::Value::Object(stored) = value else {
            return None;
        };
        let mut base = serde_json::to_value(NotifyRouting::all_off()).ok()?;
        let fields = base.as_object_mut()?;
        for (key, value) in stored {
            if key == "rss" {
                fields.insert(key, known_events(value));
                continue;
            }
            if let Some(field) = fields.get_mut(&key) {
                *field = usable_route(value);
            }
        }
        let routing: NotifyRouting = serde_json::from_value(base).ok()?;
        routing.validate().ok()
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
            lookup_public_ip: false,
            rss: BTreeSet::new(),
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

    /// Whether `kind` goes anywhere at all.
    pub fn wants(&self, kind: NotifyKind) -> bool {
        !self.route(kind).is_off() || self.rss.contains(&kind)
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

    /// Refuses a routing that could not be carried out.
    pub fn validate(mut self) -> Result<NotifyRouting, ApiError> {
        check_ids("Discord", &self.ping_discord)?;
        let routes = self.routes();
        if routes.iter().any(|r| r.desktop == Delivery::Ping) {
            return Err(ApiError::bad_request(
                "Desktop notifications can only be on or off",
            ));
        }
        if self.ping_discord.is_empty() && routes.iter().any(|r| r.discord == Delivery::Ping) {
            return Err(ApiError::bad_request("Add a Discord user id to ping first"));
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
/// costs the owner the rest of the routing, and without the built-in Telegram chat an older
/// version kept there.
fn usable_route(mut value: serde_json::Value) -> serde_json::Value {
    let Some(route) = value.as_object_mut() else {
        return value;
    };
    route.remove("telegram");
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

/// The stored RSS events this version knows, so one a newer version added never costs the owner
/// the rest of the routing.
fn known_events(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Array(mut events) => {
            events.retain(|event| NotifyKind::deserialize(event).is_ok());
            events.into()
        }
        _ => serde_json::Value::Array(Vec::new()),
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
        plugins: BTreeMap::new(),
    };
    const OFF: EventRoute = EventRoute {
        desktop: Delivery::Off,
        discord: Delivery::Off,
        plugins: BTreeMap::new(),
    };

    /// Without plugins a routing is stored and read exactly as before there were any.
    #[test]
    fn a_routing_without_plugins_is_stored_as_before() {
        let mut routing = NotifyRouting::from_legacy(None);
        let event = r#"{"desktop":"on","discord":"on"}"#;
        let expected = format!(
            concat!(
                r#"{{"agentPaused":{0},"syncLost":{0},"reconnectFailed":{0},"#,
                r#""positionChanged":{0},"signalNew":{0},"ipRefused":{0},"#,
                r#""pingDiscord":[],"lookupPublicIp":false}}"#
            ),
            event
        );
        assert_eq!(serde_json::to_string(&routing).unwrap(), expected);
        // Nor does one switched off again leave a trace.
        routing
            .sync_lost
            .plugins
            .insert("acme/c1".into(), Delivery::Off);
        let saved = routing.validate().unwrap();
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
        assert!(bad.validate().is_err());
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
        assert!(r.ping_discord.is_empty() && !r.lookup_public_ip);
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

    /// A routing an older version saved, with the built-in Telegram chat and its ping list, reads
    /// as it was for everything else.
    #[test]
    fn a_stored_built_in_telegram_route_is_ignored() {
        let mut value = serde_json::to_value(NotifyRouting::from_legacy(None)).unwrap();
        for route in [
            "agentPaused",
            "syncLost",
            "reconnectFailed",
            "positionChanged",
            "signalNew",
            "ipRefused",
        ] {
            value[route]["telegram"] = "ping".into();
        }
        value["syncLost"]["desktop"] = "off".into();
        value["syncLost"]["discord"] = "off".into();
        value["syncLost"]["plugins"] = serde_json::json!({ "telegram/dm:42": "on" });
        value["pingTelegram"] = serde_json::json!(["42"]);
        let read = NotifyRouting::from_stored(value).unwrap();
        let mut expected = NotifyRouting::from_legacy(None);
        expected.sync_lost.desktop = Delivery::Off;
        expected.sync_lost.discord = Delivery::Off;
        expected
            .sync_lost
            .plugins
            .insert("telegram/dm:42".into(), Delivery::On);
        assert_eq!(read, expected);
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

    /// An older version ignores a top-level field it does not know, and reads the rest.
    #[test]
    fn rss_events_are_stored_apart_from_the_routes() {
        let mut routing = NotifyRouting::from_legacy(None);
        routing.rss = BTreeSet::from([NotifyKind::SyncLost, NotifyKind::IpRefused]);
        let mut value = serde_json::to_value(&routing).unwrap();
        assert_eq!(value["rss"], serde_json::json!(["syncLost", "ipRefused"]));
        assert_eq!(
            value["syncLost"],
            serde_json::json!({ "desktop": "on", "discord": "on" })
        );
        assert_eq!(
            NotifyRouting::from_stored(value.clone()),
            Some(routing.clone())
        );
        value["rss"] = serde_json::json!(["syncLost", "futureEvent", 7, "ipRefused"]);
        assert_eq!(NotifyRouting::from_stored(value.clone()), Some(routing));
        value["rss"] = "x".into();
        assert!(NotifyRouting::from_stored(value).unwrap().rss.is_empty());
    }

    #[test]
    fn an_event_only_the_feed_gets_is_wanted() {
        let mut routing = NotifyRouting::all_off();
        assert!(NotifyKind::ALL.iter().all(|kind| !routing.wants(*kind)));
        routing.rss.insert(NotifyKind::SignalNew);
        assert!(routing.wants(NotifyKind::SignalNew) && !routing.wants(NotifyKind::SyncLost));
    }

    #[test]
    fn validate_refuses_bad_routes() {
        let base = NotifyRouting::from_legacy(None);
        let mut desktop_ping = base.clone();
        desktop_ping.sync_lost.desktop = Delivery::Ping;
        assert!(desktop_ping.validate().is_err());
        let mut discord_ping_no_ids = base.clone();
        discord_ping_no_ids.sync_lost.discord = Delivery::Ping;
        assert!(discord_ping_no_ids.validate().is_err());
        for bad in ["", "12a", "123456789012345678901", "-5"] {
            let mut r = base.clone();
            r.ping_discord = vec![bad.into()];
            assert!(r.validate().is_err(), "{bad:?}");
        }
        let mut dup = base.clone();
        dup.ping_discord = vec!["7".into(), "7".into()];
        assert!(dup.validate().is_err());
        let mut eleven = base.clone();
        eleven.ping_discord = (1..=11).map(|n| n.to_string()).collect();
        assert!(eleven.validate().is_err());
        let mut fine = base.clone();
        fine.ping_discord = vec!["111".into()];
        fine.sync_lost.discord = Delivery::Ping;
        assert!(fine.validate().is_ok());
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
