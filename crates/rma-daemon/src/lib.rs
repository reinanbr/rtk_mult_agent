//! `rmad`: one daemon per user, shared by every agent and session.
//!
//! Single-instance is enforced with an exclusive lock on `<socket>.lock`, so two hooks
//! racing to autostart the daemon end with exactly one running.

pub mod store;

use anyhow::{Context, Result};
use rma_core::protocol::{now_ms, Op, Request, Response, PROTOCOL_VERSION};
use std::fs::{DirBuilder, File};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use store::Store;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Notify;

#[derive(Debug, Clone)]
pub struct DaemonOptions {
    pub socket: PathBuf,
    pub lock: PathBuf,
    pub db: PathBuf,
    /// `None` = run until told to stop.
    pub idle_timeout: Option<Duration>,
    pub retention_days: u64,
}

impl DaemonOptions {
    pub fn from_config(cfg: &rma_core::Config) -> Self {
        Self {
            socket: rma_core::paths::socket_file(),
            lock: rma_core::paths::lock_file(),
            db: rma_core::paths::db_file(),
            idle_timeout: (cfg.daemon.idle_timeout_secs > 0)
                .then(|| Duration::from_secs(cfg.daemon.idle_timeout_secs)),
            retention_days: cfg.ledger.retention_days,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ServeOutcome {
    /// Served until shutdown/idle.
    Stopped,
    /// Another rmad holds the lock.
    AlreadyRunning,
}

struct State {
    store: Mutex<Store>,
    last_activity: AtomicI64,
    shutdown: Notify,
}

/// Run the daemon until a `Shutdown` request, SIGINT/SIGTERM or the idle timeout.
pub async fn serve(opts: DaemonOptions) -> Result<ServeOutcome> {
    if let Some(dir) = opts.socket.parent() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| dir.display().to_string())?;
    }
    let lock = File::create(&opts.lock).with_context(|| opts.lock.display().to_string())?;
    if lock.try_lock().is_err() {
        return Ok(ServeOutcome::AlreadyRunning);
    }

    // We hold the lock, so any existing socket file is stale.
    let _ = std::fs::remove_file(&opts.socket);
    let listener = UnixListener::bind(&opts.socket)
        .with_context(|| format!("bind {}", opts.socket.display()))?;
    std::fs::set_permissions(&opts.socket, std::fs::Permissions::from_mode(0o600))?;

    let store = Store::open(&opts.db)?;
    match store.prune(opts.retention_days, now_ms()) {
        Ok(n) if n > 0 => tracing::info!(rows = n, "pruned old ledger rows"),
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "prune failed"),
    }
    let state = Arc::new(State {
        store: Mutex::new(store),
        last_activity: AtomicI64::new(now_ms()),
        shutdown: Notify::new(),
    });
    tracing::info!(socket = %opts.socket.display(), pid = std::process::id(), "rmad listening");

    if let Some(idle) = opts.idle_timeout {
        let st = state.clone();
        tokio::spawn(async move {
            let tick = idle.min(Duration::from_secs(30));
            loop {
                tokio::time::sleep(tick).await;
                let idle_ms = now_ms() - st.last_activity.load(Ordering::Relaxed);
                if idle_ms >= idle.as_millis() as i64 {
                    tracing::info!("idle timeout, exiting");
                    st.shutdown.notify_waiters();
                    break;
                }
            }
        });
    }

    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let st = state.clone();
                    tokio::spawn(async move {
                        if let Err(e) = handle_conn(stream, st).await {
                            tracing::debug!(error = %e, "connection error");
                        }
                    });
                }
                Err(e) => tracing::warn!(error = %e, "accept failed"),
            },
            _ = state.shutdown.notified() => break,
            _ = tokio::signal::ctrl_c() => break,
            _ = sigterm.recv() => break,
        }
    }
    let _ = std::fs::remove_file(&opts.socket);
    drop(lock);
    tracing::info!("rmad stopped");
    Ok(ServeOutcome::Stopped)
}

async fn handle_conn(stream: UnixStream, state: Arc<State>) -> Result<()> {
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    while let Some(line) = lines.next_line().await? {
        state.last_activity.store(now_ms(), Ordering::Relaxed);
        let (resp, stop) = match serde_json::from_str::<Request>(&line) {
            Ok(req) if req.v != PROTOCOL_VERSION => (
                Response::err(format!(
                    "protocol v{} not supported (daemon speaks v{PROTOCOL_VERSION})",
                    req.v
                )),
                false,
            ),
            Ok(req) => dispatch(req.op, &state).await,
            Err(e) => (Response::err(format!("bad request: {e}")), false),
        };
        let mut out = serde_json::to_vec(&resp)?;
        out.push(b'\n');
        write.write_all(&out).await?;
        if stop {
            state.shutdown.notify_waiters();
            break;
        }
    }
    Ok(())
}

async fn dispatch(op: Op, state: &Arc<State>) -> (Response, bool) {
    match op {
        Op::Ping => (
            Response::ok(serde_json::json!({
                "pid": std::process::id(),
                "version": env!("CARGO_PKG_VERSION"),
            })),
            false,
        ),
        Op::Shutdown => (Response::ok(serde_json::Value::Null), true),
        op => {
            let st = state.clone();
            let res = tokio::task::spawn_blocking(move || -> Result<serde_json::Value> {
                let store = st
                    .store
                    .lock()
                    .map_err(|_| anyhow::anyhow!("store poisoned"))?;
                match op {
                    Op::LedgerPre(e) => store.ledger_pre(&e).map(|_| serde_json::Value::Null),
                    Op::LedgerPost(e) => store.ledger_post(&e).map(|_| serde_json::Value::Null),
                    Op::Gain(q) => Ok(serde_json::to_value(store.gain(&q)?)?),
                    Op::Ping | Op::Shutdown => unreachable!("handled above"),
                }
            })
            .await;
            let resp = match res {
                Ok(Ok(data)) => Response::ok(data),
                Ok(Err(e)) => Response::err(e.to_string()),
                Err(e) => Response::err(format!("internal: {e}")),
            };
            (resp, false)
        }
    }
}
