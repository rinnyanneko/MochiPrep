//! The owner's notifications to the places integration plugins can post to.

use std::collections::{BTreeMap, BTreeSet};

use mochi_plugin_protocol::integration::{CardDelivery, Destination};
use mochi_store::IntegrationRecord;
use serde::Serialize;
use tokio::sync::oneshot;

use super::keeper::{offered, Job};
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

    /// Refuses a route to a place no installed plugin names, or a delivery it does not offer: a
    /// page opened before a plugin was replaced must not route to its successor. One `saved`
    /// before stays: the place may come back, and it must not block every other change.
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
            let Some(delivery) = card_delivery(*delivery) else {
                continue;
            };
            let destinations = self.saved_destinations(id);
            let Some(destination) = destinations.iter().find(|d| d.id == place) else {
                return Err(ApiError::bad_request(format!(
                    "The plugin {id:?} does not say it can post to {place:?}"
                )));
            };
            if !destination.deliveries.contains(&delivery) {
                return Err(ApiError::bad_request(format!(
                    "{} cannot be notified that way",
                    destination.name
                )));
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
        let Ok(Some(record)) = self.integration_record(id) else {
            return;
        };
        let keeper = self.integrations.keepers.get(id);
        let Some(keeper) = keeper.filter(|_| may_notify(&record)) else {
            return;
        };
        let destinations = self.saved_destinations(id);
        let Some(destination) = destinations.iter().find(|d| d.id == place) else {
            return;
        };
        let Some(delivery) = offered(destination, delivery) else {
            return;
        };
        let queued = keeper.deliver(Job {
            destination: place.to_string(),
            delivery,
            card: message.card(&record.scopes),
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
