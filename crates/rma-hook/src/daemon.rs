//! Finding (and, if allowed, starting) the daemon from a short-lived process.

use rma_core::client::{Client, Conn, VersionMismatch};
use rma_core::protocol::PROTOCOL_VERSION;
use rma_core::protocol::{Op, Response};
use rma_core::Config;
use std::cell::RefCell;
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
        let name = format!("rmad{}", std::env::consts::EXE_SUFFIX);
        if let Some(sibling) = exe.parent().map(|d| d.join(name)) {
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
    let mut cmd = Command::new(rmad_path());
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detach(&mut cmd);
    cmd.spawn().map(|_| ())
}

/// Own process group (Unix) / no console and a new process group (Windows), so the child
/// outlives the hook and isn't killed with the agent's process group.
pub fn detach(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
}

pub fn client(cfg: &Config) -> Client {
    Client::new(
        rma_core::paths::socket_file(),
        Duration::from_millis(cfg.daemon.request_timeout_ms),
    )
}

/// An open connection to a daemon that answers ping, starting one if `autostart` is on.
/// `None` means "no daemon": callers continue without it.
pub fn connect(cfg: &Config) -> Option<Conn> {
    let client = client(cfg);
    let ping = |c: &Client| -> Option<Conn> {
        let mut conn = c.connect().ok()?;
        conn.request(Op::Ping).ok().filter(|r| r.ok).map(|_| conn)
    };
    if let Some(conn) = ping(&client) {
        return Some(conn);
    }
    if !cfg.daemon.autostart {
        return None;
    }
    // An older rmad still running after an upgrade would make every hook fail open until
    // its idle timeout: replace it. A *newer* daemon is left alone (this binary is the old one).
    if let Ok(mut conn) = client.connect() {
        match conn.request(Op::Ping) {
            Err(e) => match e.downcast_ref::<VersionMismatch>() {
                Some(m) if m.daemon < PROTOCOL_VERSION => {
                    let _ = conn.shutdown_as(m.daemon);
                    wait_gone(&client);
                }
                _ => return None,
            },
            Ok(_) => return None, // answered but not ok: leave it
        }
    }
    if spawn_detached().is_err() {
        return None;
    }
    let deadline = Instant::now() + STARTUP_WAIT;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(15));
        if let Some(conn) = ping(&client) {
            return Some(conn);
        }
    }
    None
}

/// Wait (bounded) until the old daemon released its socket.
fn wait_gone(client: &Client) {
    let deadline = Instant::now() + STARTUP_WAIT;
    while Instant::now() < deadline && client.connect().is_ok() {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A [`crate::Sink`] that connects (and autostarts) on the first event, then reuses the
/// connection, so hook invocations that send nothing never touch the socket.
pub struct LazyDaemon<'a> {
    cfg: &'a Config,
    conn: RefCell<Option<Option<Conn>>>,
}

impl<'a> LazyDaemon<'a> {
    pub fn new(cfg: &'a Config) -> Self {
        Self {
            cfg,
            conn: RefCell::new(None),
        }
    }
}

impl crate::Sink for LazyDaemon<'_> {
    fn send(&self, op: Op) -> Option<Response> {
        let mut slot = self.conn.borrow_mut();
        let conn = slot.get_or_insert_with(|| connect(self.cfg));
        let resp = conn.as_mut()?.request(op);
        match resp {
            Ok(r) => Some(r),
            Err(_) => {
                // Broken connection: don't retry within this hook invocation.
                *slot = Some(None);
                None
            }
        }
    }
}
