//! The RSS feed's place in the runtime: turning it on and off, its link, and its entries. What is
//! served, and to whom, is `crate::rss`.
//!
//! The listener runs exactly while the feed's config is loaded, so with a master password it opens
//! only after the unlock, as nothing is sent to the webhook before it either.

use std::io::ErrorKind;
use std::net::{Ipv4Addr, TcpListener};
use std::sync::Arc;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use mochi_core::paper::{PaperStore, StoreFailure};
use mochi_store::{set_setting, StoreError};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::Serialize;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::notify::{ChannelConfig, NotifyKind, RSS};
use super::notify_message::Message;
use super::notify_routing::NOTIFY_ROUTING_SETTING;
use super::vault::store_failure;
use super::{unix_ms, Runtime};
use crate::error::ApiError;
use crate::rss::{addresses, render, serve, Feed, LIMITS, PATH};

/// Entries kept, the newest first to be read. A reader that was away longer misses the rest.
const KEPT: usize = 100;

/// The listener while it runs. Dropping it ends the listener.
struct Listener {
    port: u16,
    feed: watch::Sender<Arc<Feed>>,
    task: JoinHandle<()>,
}

#[derive(Default)]
pub(super) struct RssFeed {
    listener: Option<Listener>,
    /// Why the port could not be opened, in words.
    problem: Option<String>,
    /// Listeners told to end, whose port may still be open for a moment.
    ending: Vec<JoinHandle<()>>,
}

impl RssFeed {
    fn stop(&mut self) {
        if let Some(Listener { task, .. }) = self.listener.take() {
            self.ending.push(task);
        }
    }
}

/// What the Settings page sees of the feed. The link comes on its own, when it is asked for.
#[derive(Clone, Debug, Serialize)]
pub struct RssSettings {
    /// `None` while the config cannot be read.
    pub port: Option<u16>,
    pub problem: Option<String>,
}

/// Where a reader on one network finds the feed.
#[derive(Clone, Debug, Serialize)]
pub struct RssLink {
    /// The network adapter's name, or `None` for this computer itself.
    pub network: Option<String>,
    pub url: String,
}

/// 128 random bits, in characters a link can hold.
fn new_key() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn open_port(host: Ipv4Addr, port: u16) -> Result<TcpListener, String> {
    let open = || {
        // Windows lets one program have a port on every address and another the same one on this
        // computer's alone. Then a tunnel here would reach the other, so ask for both.
        drop(TcpListener::bind((Ipv4Addr::LOCALHOST, port))?);
        let listener = TcpListener::bind((host, port))?;
        listener.set_nonblocking(true)?;
        Ok(listener)
    };
    open().map_err(|error: std::io::Error| match error.kind() {
        ErrorKind::AddrInUse => {
            format!("Port {port} is already used by another program. Choose another port.")
        }
        ErrorKind::PermissionDenied => {
            format!("The system does not allow port {port}. Choose another port.")
        }
        _ => format!("Port {port} could not be opened. Choose another port."),
    })
}

impl Runtime {
    fn rss_config(&self) -> Option<(u16, &str)> {
        match self.notifier.channels.get(RSS) {
            Some(ChannelConfig::Rss { port, key }) => Some((*port, key)),
            _ => None,
        }
    }

    /// The feed as it reads now, under `key`.
    fn rss_now(&self, key: &str) -> Result<Arc<Feed>, StoreError> {
        let items = mochi_store::rss_items(self.connection())?;
        Ok(Arc::new(Feed {
            key: key.into(),
            xml: render(&items).into(),
        }))
    }

    fn open_rss(&self, port: u16, key: &str) -> Result<Listener, String> {
        if self.api_port == Some(port) {
            return Err(format!(
                "Port {port} is the one MochiPrep itself runs on. Choose another port."
            ));
        }
        let unread = |_| "The kept notifications could not be read".to_string();
        let (feed, reader) = watch::channel(self.rss_now(key).map_err(unread)?);
        let listener = tokio::net::TcpListener::from_std(open_port(self.rss_host, port)?)
            .map_err(|_| format!("Port {port} could not be opened. Choose another port."))?;
        let task = tokio::spawn(serve(listener, reader, LIMITS));
        Ok(Listener { port, feed, task })
    }

    /// Makes the listener match the loaded config. A port that cannot be opened is said in
    /// Settings, and nothing else stops for it.
    pub(super) fn follow_rss_config(&mut self) {
        let Some((port, key)) = self.rss_config().map(|(port, key)| (port, key.to_string())) else {
            self.rss.stop();
            self.rss.problem = None;
            return;
        };
        if self.rss.listener.as_ref().is_some_and(|l| l.port == port) {
            return self.publish_rss();
        }
        self.rss.stop();
        match self.open_rss(port, &key) {
            Ok(listener) => {
                self.rss.listener = Some(listener);
                self.rss.problem = None;
            }
            Err(problem) => {
                tracing::warn!(%problem, "the RSS feed is not available");
                self.rss.problem = Some(problem);
            }
        }
    }

    fn publish_rss(&self) {
        if let Err(error) = self.try_publish_rss() {
            tracing::warn!(%error, "could not read the RSS feed's entries");
        }
    }

    /// Serves the entries as they are now, under the config's key.
    fn try_publish_rss(&self) -> Result<(), StoreError> {
        let (Some(listener), Some((_, key))) = (&self.rss.listener, self.rss_config()) else {
            return Ok(());
        };
        let (feed, read) = match self.rss_now(key) {
            Ok(feed) => (feed, Ok(())),
            // The text it had, but under this key: a replaced link must stop working all the same.
            Err(error) => {
                let xml = listener.feed.borrow().xml.clone();
                let key = key.into();
                (Arc::new(Feed { key, xml }), Err(error))
            }
        };
        listener.feed.send_replace(feed);
        read
    }

    /// Adds `message` as the newest entry. Nothing is kept while the feed is off or its config is
    /// locked, as nothing is sent to the webhook then.
    pub(super) fn add_to_rss(&self, message: &Message) -> Result<(), StoreError> {
        if self.rss_config().is_none() {
            return Ok(());
        }
        let (title, body) = message.entry();
        mochi_store::add_rss_item(self.connection(), message.at(), &title, &body, KEPT)?;
        self.try_publish_rss()
    }

    /// Adds a test entry, and says whether it can be read. `None` while the feed is off.
    pub fn test_rss(&self, message: &Message) -> Option<Result<(), String>> {
        self.rss_config()?;
        let added = self
            .add_to_rss(message)
            .map_err(|_| "the entry could not be saved".to_string());
        let problem = self.rss.problem.clone().map_or(Ok(()), Err);
        Some(added.and(problem))
    }

    pub(super) fn rss_settings(&self) -> RssSettings {
        RssSettings {
            port: self.rss_config().map(|(port, _)| port),
            problem: self.rss.problem.clone(),
        }
    }

    /// Turns the feed on at `port`, with every event, or moves it there with its link's key and
    /// its events as they are. A port that cannot be opened changes nothing.
    pub fn turn_on_rss(&mut self, port: u16) -> Result<(), ApiError> {
        let before = self.rss_config().map(|(_, key)| key.to_string());
        let key = before.clone().unwrap_or_else(new_key);
        let config = ChannelConfig::Rss {
            port,
            key: key.clone(),
        }
        .validate()?;
        let row = self.stored_channel(&config)?;
        let runs_there = self.rss.listener.as_ref().is_some_and(|l| l.port == port);
        let opened = if runs_there {
            None
        } else {
            Some(self.open_rss(port, &key).map_err(ApiError::bad_request)?)
        };
        let mut routing = self.notify_routing();
        if before.is_none() {
            routing.rss = NotifyKind::ALL.into();
        }
        self.write_rss(|conn| {
            if before.is_none() {
                // Left by a version that forgets the feed's config but does not know its entries.
                mochi_store::clear_rss_items(conn)?;
            }
            row.save(conn, unix_ms())?;
            set_setting(conn, NOTIFY_ROUTING_SETTING, &routing)
        })?;
        if opened.is_some() {
            self.rss.stop();
            self.rss.listener = opened;
        }
        self.rss.problem = None;
        self.notifier.channels.insert(RSS, config);
        if before.is_none() {
            // Its text was made while the port was tried, before the entries were cleared.
            self.publish_rss();
        }
        Ok(())
    }

    /// Closes the port and deletes the link and the entries. No event goes to it any more.
    pub fn turn_off_rss(&mut self) -> Result<(), ApiError> {
        self.write_rss(|conn| {
            mochi_store::delete_notification_channel(conn, RSS)?;
            self.forget_rss(conn)
        })?;
        self.notifier.channels.remove(RSS);
        self.follow_rss_config();
        Ok(())
    }

    /// Deletes the entries and switches the feed's events off, inside the caller's transaction.
    pub(super) fn forget_rss(&self, conn: &rusqlite::Connection) -> Result<(), StoreError> {
        mochi_store::clear_rss_items(conn)?;
        let mut routing = self.notify_routing();
        if routing.rss.is_empty() {
            return Ok(());
        }
        routing.rss.clear();
        set_setting(conn, NOTIFY_ROUTING_SETTING, &routing)
    }

    /// Gives the feed a new link. The old one stops working at once, and the entries stay.
    pub fn renew_rss_link(&mut self) -> Result<(), ApiError> {
        let (port, _) = self.rss_config().ok_or_else(rss_off)?;
        self.save_notification_channel(ChannelConfig::Rss {
            port,
            key: new_key(),
        })
    }

    /// The feed's links, which hold its key: only for the owner who asks to see them.
    pub fn rss_links(&self) -> Result<Vec<RssLink>, ApiError> {
        let (port, key) = self.rss_config().ok_or_else(rss_off)?;
        let links = addresses().into_iter().map(|(network, ip)| RssLink {
            network,
            url: format!("http://{ip}:{port}{PATH}{key}"),
        });
        Ok(links.collect())
    }

    /// The listeners that are ending. Once they have, their ports can be opened again.
    pub fn ending_rss(&mut self) -> Vec<JoinHandle<()>> {
        std::mem::take(&mut self.rss.ending)
    }

    fn write_rss(
        &self,
        write: impl FnOnce(&rusqlite::Connection) -> Result<(), StoreError>,
    ) -> Result<(), ApiError> {
        let store = self.engine.store();
        store
            .transaction(|| -> Result<(), StoreFailure> {
                write(store.connection()).map_err(store_failure)
            })
            .map_err(|e| self.api_error(e))
    }
}

fn rss_off() -> ApiError {
    ApiError::bad_request("The RSS feed is off, or the master password is locked")
}
