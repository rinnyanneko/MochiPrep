//! The JSON Lines protocol between MochiPrep and an exchange plugin: what a plugin declares
//! ([`manifest`]), what the core asks ([`messages`]) and the neutral rows both sides speak
//! ([`venue`]). The core decides every safety rule; a plugin only translates calls.
//!
//! [`integration`] is the separate protocol of an integration plugin (a chat platform).

pub mod integration;
pub mod manifest;
pub mod messages;
pub mod venue;

/// The exchange protocol's version. Bumped on any change a plugin built for an older version could not read.
pub const PROTOCOL_VERSION: u32 = 1;
