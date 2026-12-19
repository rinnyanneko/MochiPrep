//! The owner's notifications to the places integration plugins can post to.

use std::collections::{BTreeMap, BTreeSet};

use mochi_plugin_protocol::integration::{CardDelivery, Destination};
use mochi_store::IntegrationRecord;
use serde::Serialize;
use tokio::sync::oneshot;

use super::keeper::Job;
use crate::error::ApiError;
use crate::runtime::notify_message::Message;
use crate::runtime::notify_routing::{plugin_key, Delivery};
use crate::runtime::Runtime;

const NOTIFY: &str = "notify";

/// A place a plugin can post to, as the Notifications settings offer it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PluginDestination {
    /// `<plugin id>/<destination id>`, as a route names it.
    pub key: String,
    /// The plugin's name.
    pub plugin: String,
    pub name: String,
    pub private: bool,
    pub deliveries: BTreeSet<CardDelivery>,
}

/// How a test to one place went; an error when the plugin dropped it.
pub type TestOutcome = oneshot::Receiver<Result<(), String>>;

fn may_notify(record: &IntegrationRecord) -> bool {
    record.enabled && record.scopes.iter().any(|scope| scope == NOTIFY)
}

impl Runtime {
    fn saved_destinations(&self, id: &str) -> Vec<Destination> {
        mochi_store::integration_destinations(self.connection(), id)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Every place a plugin that may notify last said it can post to.
    pub(in crate::runtime) fn plugin_destinations(
        &self,
    ) -> Result<Vec<PluginDestination>, ApiError> {
        let mut places = Vec::new();
        for record in self.integration_records()?.iter().filter(|r| may_notify(r)) {
            let name = self
                .integrations
                .manifest(&record.id)
                .map_or(&record.id, |manifest| &manifest.name);
            for destination in self.saved_destinations(&record.id) {
                places.push(PluginDestination {
                    key: format!("{}/{}", record.id, destination.id),
                    plugin: name.clone(),
                    name: destination.name,
                    private: destination.private,
                    deliveries: destination.deliveries,
                });
            }
        }
        Ok(places)
    }

    /// Refuses a route to a plugin that is not installed, or a delivery its destination does not
    /// offer. One to a place the plugin does not name right now stays: it may come back. So does
    /// one `saved` before, or a place that now offers less would block every other change.
    pub(in crate::runtime) fn check_plugin_routes(
        &self,
        routes: &BTreeMap<String, Delivery>,
        saved: &BTreeMap<String, Delivery>,
    ) -> Result<(), ApiError> {
        for (key, delivery) in routes {
            if saved.get(key) == Some(delivery) {
                continue;
            }
            let Some((id, place)) = plugin_key(key) else {
                return Err(ApiError::bad_request(
                    "That is not a place a plugin can post to",
                ));
            };
            self.required_integration(id)
                .map_err(|_| ApiError::bad_request(format!("No integration is called {id:?}")))?;
            let offered = self
                .saved_destinations(id)
                .into_iter()
                .find(|destination| destination.id == place);
            if let (Some(offered), Some(delivery)) = (offered, card_delivery(*delivery)) {
                if !offered.deliveries.contains(&delivery) {
                    return Err(ApiError::bad_request(format!(
                        "{} cannot be notified that way",
                        offered.name
                    )));
                }
            }
        }
        Ok(())
    }

    /// Queues `message` for each of `routes` its plugin can post to now.
    pub(in crate::runtime) fn notify_integrations(
        &self,
        message: &Message,
        routes: &BTreeMap<String, Delivery>,
    ) {
        for (key, delivery) in routes {
            let (Some((id, place)), Some(delivery)) = (plugin_key(key), card_delivery(*delivery))
            else {
                continue;
            };
            self.queue_card(message, id, place, Some(delivery), None);
        }
    }

    /// Sends `message` once to every place a plugin can post to, each the quietest way it has.
    pub fn test_integrations(
        &self,
        message: &Message,
    ) -> Result<Vec<(String, TestOutcome)>, ApiError> {
        Ok(self
            .plugin_destinations()?
            .into_iter()
            .filter_map(|place| {
                let (done, outcome) = oneshot::channel();
                let (id, destination) = plugin_key(&place.key)?;
                self.queue_card(message, id, destination, None, Some(done));
                Some((place.key, outcome))
            })
            .collect())
    }

    /// Queues one card, if plugin `id` may notify, runs and names `place`. A delivery the place
    /// no longer offers becomes one it does: an alert is never lost over how loud it is.
    fn queue_card(
        &self,
        message: &Message,
        id: &str,
        place: &str,
        delivery: Option<CardDelivery>,
        done: Option<oneshot::Sender<Result<(), String>>>,
    ) {
        let allowed =
            matches!(self.integration_record(id), Ok(Some(record)) if may_notify(&record));
        let Some(keeper) = self.integrations.keepers.get(id).filter(|_| allowed) else {
            return;
        };
        let destinations = self.saved_destinations(id);
        let Some(destination) = destinations.iter().find(|d| d.id == place) else {
            return;
        };
        let Some(delivery) = delivery
            .filter(|delivery| destination.deliveries.contains(delivery))
            .or_else(|| destination.deliveries.first().copied())
        else {
            return;
        };
        let users = match delivery {
            CardDelivery::On => Vec::new(),
            CardDelivery::Ping => mochi_store::integration_access(self.connection(), id)
                .unwrap_or_default()
                .users
                .into_iter()
                .filter(|user| user.ping)
                .map(|user| user.id)
                .collect(),
        };
        let queued = keeper.deliver(Job {
            destination: place.to_string(),
            delivery,
            users,
            card: message.card(),
            done,
        });
        if !queued {
            tracing::warn!(plugin = %id, "a notification was dropped: the plugin is not keeping up or not running");
        }
    }
}

fn card_delivery(delivery: Delivery) -> Option<CardDelivery> {
    match delivery {
        Delivery::Off => None,
        Delivery::On => Some(CardDelivery::On),
        Delivery::Ping => Some(CardDelivery::Ping),
    }
}
