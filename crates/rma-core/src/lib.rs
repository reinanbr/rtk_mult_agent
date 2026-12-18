//! Shared types for `rtk_mult_agent`: agent identity, hook payloads, configuration,
//! filesystem locations and the daemon wire protocol.
//!
//! The facts these types rely on (field names, which fields are present for subagents)
//! are recorded in `docs/VERIFIED_ASSUMPTIONS.md`.

pub mod agent;
pub mod budget;
pub mod cachekey;
pub mod client;
pub mod cmdline;
pub mod config;
pub mod paths;
pub mod payload;
pub mod peers;
pub mod protocol;
pub mod redact;
pub mod transport;

pub use agent::AgentId;
pub use config::Config;
pub use payload::HookPayload;

/// Rough token estimate used everywhere until real `usage` figures exist (phase 2).
/// Same heuristic as RTK (`chars / 4`), applied to bytes, rounded up.
pub fn estimate_tokens(bytes: u64) -> u64 {
    bytes.div_ceil(4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_estimate_rounds_up() {
        assert_eq!(estimate_tokens(0), 0);
        assert_eq!(estimate_tokens(1), 1);
        assert_eq!(estimate_tokens(4), 1);
        assert_eq!(estimate_tokens(5), 2);
    }
}
