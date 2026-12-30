//! Filesystem locations. XDG-style on Linux and macOS alike (documented in the README);
//! every location can be overridden by an environment variable, which tests use.

use std::path::{Path, PathBuf};

pub const APP: &str = "rtk_mult_agent";

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn home() -> PathBuf {
    env_path("HOME")
        .or_else(|| env_path("USERPROFILE"))
        .unwrap_or_else(std::env::temp_dir)
}

/// `$RMA_HOME` puts everything (config, data, socket) under one directory.
fn rma_home() -> Option<PathBuf> {
    env_path("RMA_HOME")
}

pub fn config_dir() -> PathBuf {
    rma_home()
        .or_else(|| env_path("XDG_CONFIG_HOME").map(|p| p.join(APP)))
        .or_else(|| {
            cfg!(windows)
                .then(|| env_path("APPDATA").map(|p| p.join(APP)))
                .flatten()
        })
        .unwrap_or_else(|| home().join(".config").join(APP))
}

pub fn config_file() -> PathBuf {
    env_path("RMA_CONFIG").unwrap_or_else(|| config_dir().join("config.toml"))
}

pub fn data_dir() -> PathBuf {
    rma_home()
        .or_else(|| env_path("XDG_DATA_HOME").map(|p| p.join(APP)))
        .or_else(|| {
            cfg!(windows)
                .then(|| env_path("LOCALAPPDATA").map(|p| p.join(APP)))
                .flatten()
        })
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

/// Unix socket paths are limited (`sun_path`: 108 bytes on Linux, 104 on macOS).
pub const MAX_SOCKET_PATH: usize = 100;

/// The daemon's Unix socket, or on Windows its endpoint file (see [`crate::transport`]).
pub fn socket_file() -> PathBuf {
    shorten_socket(env_path("RMA_SOCKET").unwrap_or_else(|| runtime_dir().join("rmad.sock")))
}

/// A path that fits `sun_path`: unchanged if short enough, else
/// `<tmp>/rma-<hash of the long path>/rmad.sock` (deterministic, so every process agrees).
/// That directory sits in a shared temp dir, so both sides check it with
/// [`socket_dir_is_private`] before trusting it.
pub fn shorten_socket(p: PathBuf) -> PathBuf {
    if cfg!(windows) || p.as_os_str().len() <= MAX_SOCKET_PATH {
        return p;
    }
    let h = blake3::hash(p.as_os_str().as_encoded_bytes()).to_hex();
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|d| d.is_absolute() && d.as_os_str().len() < 60)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join(format!("rma-{}", &h[..16])).join("rmad.sock")
}

/// Is `sock` a shortened path (see [`shorten_socket`])?
pub fn is_shortened(sock: &Path) -> bool {
    sock.parent()
        .and_then(|d| d.file_name())
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("rma-") && n.len() == 20)
}

/// The socket's directory is owned by the same user as `$HOME` and not accessible to
/// others. Guards the shortened path in a shared temp dir against another user
/// pre-creating it.
#[cfg(windows)]
pub fn socket_dir_is_private(_sock: &Path) -> bool {
    false
}

/// See the Unix version.
#[cfg(unix)]
pub fn socket_dir_is_private(sock: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Some(dir), Some(home)) = (sock.parent(), std::env::var_os("HOME")) else {
        return false;
    };
    match (std::fs::symlink_metadata(dir), std::fs::metadata(home)) {
        (Ok(d), Ok(h)) => d.is_dir() && d.uid() == h.uid() && d.mode() & 0o077 == 0,
        _ => false,
    }
}

/// Repo maps shared by every session on the same repo state (`rma_map::build_shared`).
/// `rma account` config dirs (each one is a `CLAUDE_CONFIG_DIR`).
pub fn accounts_dir() -> PathBuf {
    data_dir().join("accounts")
}

/// Conversations of `rma chat`, one directory each.
pub fn chats_dir() -> PathBuf {
    data_dir().join("chats")
}

pub fn maps_dir() -> PathBuf {
    data_dir().join("maps")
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

#[cfg(all(test, unix))]
mod socket_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn long_socket_paths_are_shortened_deterministically() {
        let short = PathBuf::from("/run/user/1000/rtk_mult_agent/rmad.sock");
        assert_eq!(shorten_socket(short.clone()), short);
        let long = PathBuf::from(format!("/tmp/{}/rmad.sock", "x".repeat(120)));
        let a = shorten_socket(long.clone());
        assert_eq!(a, shorten_socket(long));
        assert!(a.as_os_str().len() <= MAX_SOCKET_PATH, "{}", a.display());
        assert!(is_shortened(&a));
        assert!(!is_shortened(&short));
    }

    #[cfg(unix)]
    #[test]
    fn private_dir_check() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let sock = d.path().join("rmad.sock");
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(socket_dir_is_private(&sock));
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(!socket_dir_is_private(&sock));
    }
}
