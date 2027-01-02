//! Provider protocols and deterministic analysis primitives. No execution or accounting.
mod indicators;
mod mock;
mod prompt;
mod redact;
mod remote;
mod scan_prompt;
mod types;

pub use indicators::indicator_snapshot;
pub use mock::MockProvider;
pub use prompt::{
    build_multi_system_prompt, build_multi_user_prompt, build_system_prompt, build_user_prompt,
    with_news, with_no_venue_trailing, with_owner_message, with_past_trades,
    with_ratio_only_trailing, with_refusal, with_staged_exit, with_trailing_exit,
};
pub use redact::redact_secrets;
pub use remote::{RemoteOptions, RemoteProvider};
pub use scan_prompt::{
    build_scan_system_prompt, build_scan_user_prompt, with_leaving_pairs, ScanPair,
};
pub use types::*;
