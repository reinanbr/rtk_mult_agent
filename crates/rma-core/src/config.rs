//! `config.toml`. Every key has a default, so a missing file is a valid config.
//! See `config.toml.example` at the repo root for the documented version.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub daemon: DaemonConfig,
    pub rtk: RtkConfig,
    pub ledger: LedgerConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct DaemonConfig {
    /// Start `rmad` automatically when a hook finds no daemon.
    pub autostart: bool,
    /// Exit after this many seconds without requests (0 = never).
    pub idle_timeout_secs: u64,
    /// Socket read/write timeout used by hooks. Hooks fail open when it expires.
    pub request_timeout_ms: u64,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            autostart: true,
            idle_timeout_secs: 30 * 60,
            request_timeout_ms: 200,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct RtkConfig {
    /// `rtk` binary (name looked up on PATH, or absolute path). Works with `rtk` and `rtk-oss`.
    pub binary: String,
    /// Kill `rtk hook claude` after this long; the call then runs without RTK's rewrite.
    pub hook_timeout_ms: u64,
}

impl Default for RtkConfig {
    fn default() -> Self {
        Self {
            binary: "rtk".into(),
            hook_timeout_ms: 5_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct LedgerConfig {
    pub enabled: bool,
    /// Store the command text (otherwise only sizes and ids are recorded).
    pub record_commands: bool,
    /// Delete ledger rows older than this many days (0 = keep forever).
    pub retention_days: u64,
}

impl Default for LedgerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            record_commands: true,
            retention_days: 90,
        }
    }
}

impl Config {
    pub fn from_toml(text: &str) -> Result<Self> {
        toml::from_str(text).context("invalid rtk_mult_agent config")
    }

    /// Load from `path`; a missing file yields the defaults.
    pub fn load_from(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_toml(&text).with_context(|| path.display().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| path.display().to_string()),
        }
    }

    /// Load the user config (`$RMA_CONFIG` or the default location).
    pub fn load() -> Result<Self> {
        Self::load_from(&crate::paths::config_file())
    }

    /// Like [`Config::load`] but never fails: hooks must not break the agent because of a
    /// typo in the config. Errors are reported by `rtk_mult_agent doctor`.
    pub fn load_or_default() -> Self {
        Self::load().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_config_is_default() {
        assert_eq!(Config::from_toml("").unwrap(), Config::default());
    }

    #[test]
    fn partial_config_keeps_other_defaults() {
        let c = Config::from_toml("[rtk]\nbinary = \"rtk-oss\"\n").unwrap();
        assert_eq!(c.rtk.binary, "rtk-oss");
        assert_eq!(c.rtk.hook_timeout_ms, 5_000);
        assert!(c.daemon.autostart);
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(Config::from_toml("[daemon]\nautostrat = true\n").is_err());
    }

    #[test]
    fn missing_file_is_default() {
        let dir = tempfile::tempdir().unwrap();
        let c = Config::load_from(&dir.path().join("nope.toml")).unwrap();
        assert_eq!(c, Config::default());
    }

    #[test]
    fn example_config_parses() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config.toml.example");
        let text = std::fs::read_to_string(path).unwrap();
        Config::from_toml(&text).unwrap();
    }
}
