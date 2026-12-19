//! The exchange-neutral side of an exchange plugin: what every plugin program does the same way,
//! so each exchange crate keeps only what is its own (URLs, message shapes, parsing, credential
//! fields).
//!
//! - [`feed`]: the public market-data driver (connection lifecycle, reconnect with backoff,
//!   status, tracking, REST polling while the socket is down), generic over a
//!   [`feed::FeedProtocol`] that knows one exchange's messages.
//! - [`private`]: a session's private WebSocket, which only says when its account changed.
//! - [`serve`]: the JSON Lines serve loop (`mochi-plugin-protocol`), with one worker per session,
//!   generic over an [`serve::Exchange`] that opens sessions.
//! - [`integration`]: the same for an integration plugin (a chat platform), over its own
//!   protocol.
//! - `test_support` (feature `test-support`): the in-memory harness the plugins' tests share.

pub mod feed;
pub mod integration;
pub mod private;
pub mod serve;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
