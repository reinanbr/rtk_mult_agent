//! Finding (and, if allowed, starting) the daemon from a short-lived hook process.

use rma_core::client::Client;
use rma_core::Config;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long a hook waits for a freshly started daemon before giving up (fail open).
const STARTUP_WAIT: Duration = Duration::from_millis(300);

/// Locate `rmad`: `$RMA_RMAD`, then next to the running binary, then `PATH`.
pub fn rmad_path() -> PathBuf {
    if let Some(p) = std::env::var_os("RMA_RMAD").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(sibling) = exe.parent().map(|d| d.join("rmad")) {
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    PathBuf::from("rmad")
}

/// Start `rmad` detached (own process group, no inherited stdio), so it outlives the hook
/// and isn't killed with Claude Code's hook process group.
pub fn spawn_detached() -> std::io::Result<()> {
    Command::new(rmad_path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(|_| ())
}

/// A client for a daemon that answers ping, starting one if `autostart` is on.
/// `None` means "no daemon": callers continue without it.
pub fn connect(cfg: &Config) -> Option<Client> {
    let client = Client::new(
        rma_core::paths::socket_file(),
        Duration::from_millis(cfg.daemon.request_timeout_ms),
    );
    if client.ping() {
        return Some(client);
    }
    if !cfg.daemon.autostart || spawn_detached().is_err() {
        return None;
    }
    let deadline = Instant::now() + STARTUP_WAIT;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(15));
        if client.ping() {
            return Some(client);
        }
    }
    None
}

/// A [`crate::Sink`] that connects (and autostarts) only when the first event is sent,
/// so hook invocations that record nothing never touch the socket.
pub struct LazyDaemon<'a> {
    cfg: &'a Config,
    client: std::cell::OnceCell<Option<Client>>,
}

impl<'a> LazyDaemon<'a> {
    pub fn new(cfg: &'a Config) -> Self {
        Self {
            cfg,
            client: std::cell::OnceCell::new(),
        }
    }
}

impl crate::Sink for LazyDaemon<'_> {
    fn send(&self, op: rma_core::protocol::Op) {
        self.client.get_or_init(|| connect(self.cfg)).send(op);
    }
}
