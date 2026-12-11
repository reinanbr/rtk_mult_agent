//! Filesystem locations. XDG-style on Linux and macOS alike (documented in the README);
//! every location can be overridden by an environment variable, which tests use.

use std::path::PathBuf;

pub const APP: &str = "rtk_mult_agent";

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn home() -> PathBuf {
    env_path("HOME").unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// `$RMA_HOME` puts everything (config, data, socket) under one directory.
fn rma_home() -> Option<PathBuf> {
    env_path("RMA_HOME")
}

pub fn config_dir() -> PathBuf {
    rma_home()
        .or_else(|| env_path("XDG_CONFIG_HOME").map(|p| p.join(APP)))
        .unwrap_or_else(|| home().join(".config").join(APP))
}

pub fn config_file() -> PathBuf {
    env_path("RMA_CONFIG").unwrap_or_else(|| config_dir().join("config.toml"))
}

pub fn data_dir() -> PathBuf {
    rma_home()
        .or_else(|| env_path("XDG_DATA_HOME").map(|p| p.join(APP)))
        .unwrap_or_else(|| home().join(".local").join("share").join(APP))
}

pub fn db_file() -> PathBuf {
    data_dir().join("rma.db")
}

/// Directory for the socket and lock file. Prefers `$XDG_RUNTIME_DIR` (per-user, 0700).
pub fn runtime_dir() -> PathBuf {
    rma_home()
        .or_else(|| env_path("XDG_RUNTIME_DIR").map(|p| p.join(APP)))
        .unwrap_or_else(|| data_dir().join("run"))
}

pub fn socket_file() -> PathBuf {
    env_path("RMA_SOCKET").unwrap_or_else(|| runtime_dir().join("rmad.sock"))
}

pub fn lock_file() -> PathBuf {
    socket_file().with_extension("lock")
}

pub fn log_file() -> PathBuf {
    data_dir().join("rmad.log")
}

/// Where `init` keeps backups of settings files it modified.
pub fn backups_dir() -> PathBuf {
    data_dir().join("backups")
}
