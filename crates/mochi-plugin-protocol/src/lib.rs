//! The JSON Lines protocol between MochiPrep and an exchange plugin: what a plugin declares
//! ([`manifest`]), what the core asks ([`messages`]) and the neutral rows both sides speak
//! ([`venue`]). The core decides every safety rule; a plugin only translates calls.

pub mod manifest;
pub mod messages;
pub mod venue;

/// Bumped on any change a plugin built for an older version could not read.
pub const PROTOCOL_VERSION: u32 = 1;
