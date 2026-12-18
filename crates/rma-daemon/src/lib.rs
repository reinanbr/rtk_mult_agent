//! `rmad`: one daemon per user, shared by every agent and session.
//!
//! Single-instance is enforced with an exclusive lock on `<socket>.lock`, so two hooks
//! racing to autostart the daemon end with exactly one running.

pub mod cache;
pub mod rtk_history;
pub mod store;

use anyhow::{Context, Result};
use cache::{Begin, CacheState, Limits};
use rma_core::protocol::{
    now_ms, unb64, CacheBegin, CacheReply, Op, Request, Response, PROTOCOL_VERSION,
};
use std::fs::{DirBuilder, File};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use store::Store;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::Notify;

#[derive(Debug, Clone)]
pub struct DaemonOptions {
    pub socket: PathBuf,
    pub lock: PathBuf,
    pub db: PathBuf,
    /// `None` = run until told to stop.
    pub idle_timeout: Option<Duration>,
    pub retention_days: u64,
    pub limits: Limits,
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
            limits: Limits {
                writer_timeout_ms: cfg.cache.writer_timeout_secs as i64 * 1000,
                background_volatile_ms: cfg.cache.background_volatile_secs as i64 * 1000,
                max_output_bytes: cfg.cache.max_output_bytes as usize,
            },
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

/// Cached entries are dropped after this long whatever TTL clients ask for, and at most
/// this many are kept.
const SWEEP_MAX_AGE_MS: i64 = 24 * 3_600_000;
const SWEEP_MAX_ENTRIES: i64 = 5_000;

struct State {
    // Lock order: cache, then store.
    cache: Mutex<CacheState>,
    store: Mutex<Store>,
    last_activity: AtomicI64,
    next_conn: AtomicU64,
    /// (session, agent, level) already told to that agent.
    budget_told: Mutex<std::collections::HashSet<(String, String, rma_core::budget::Level)>>,
    once: Mutex<std::collections::HashSet<String>>,
    shutdown: Notify,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // A panic while holding the lock leaves consistent-enough state for a cache.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Run the daemon until a `Shutdown` request, SIGINT/SIGTERM or the idle timeout.
pub async fn serve(opts: DaemonOptions) -> Result<ServeOutcome> {
    if let Some(dir) = opts.socket.parent() {
        let mut b = DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(dir).with_context(|| dir.display().to_string())?;
    }
    if rma_core::paths::is_shortened(&opts.socket)
        && !rma_core::paths::socket_dir_is_private(&opts.socket)
    {
        anyhow::bail!(
            "refusing {}: its directory is not private to this user",
            opts.socket.display()
        );
    }
    let lock_file = File::create(&opts.lock).with_context(|| opts.lock.display().to_string())?;
    if lock_file.try_lock().is_err() {
        return Ok(ServeOutcome::AlreadyRunning);
    }

    // We hold the lock, so any existing socket/endpoint file is stale.
    let _ = std::fs::remove_file(&opts.socket);
    let listener = Listener::bind(&opts.socket).await?;

    let store = Store::open(&opts.db)?;
    // Epochs and in-flight state live in memory: entries from a previous run are unusable.
    store.cache_clear()?;
    match store.prune(opts.retention_days, now_ms()) {
        Ok(n) if n > 0 => tracing::info!(rows = n, "pruned old ledger rows"),
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "prune failed"),
    }
    let state = Arc::new(State {
        cache: Mutex::new(CacheState::new(opts.limits.clone())),
        store: Mutex::new(store),
        last_activity: AtomicI64::new(now_ms()),
        next_conn: AtomicU64::new(1),
        budget_told: Mutex::new(Default::default()),
        once: Mutex::new(Default::default()),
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
    {
        let st = state.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let st = st.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    lock(&st.store).cache_sweep(now_ms(), SWEEP_MAX_AGE_MS, SWEEP_MAX_ENTRIES)
                })
                .await;
            }
        });
    }

    let terminate = terminate_signal()?;
    tokio::pin!(terminate);
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(conn) => {
                    let st = state.clone();
                    tokio::spawn(async move {
                        let r = match conn {
                            #[cfg(unix)]
                            Accepted::Unix(s) => {
                                let (r, w) = s.into_split();
                                handle_conn(r, w, st).await
                            }
                            #[cfg(windows)]
                            Accepted::Tcp(s, token) => {
                                let (r, w) = s.into_split();
                                let mut r = BufReader::new(r);
                                let mut first = String::new();
                                match r.read_line(&mut first).await {
                                    Ok(_) if first.trim_end() == token.as_str() => {
                                        handle_conn(r, w, st).await
                                    }
                                    _ => Ok(()), // wrong or missing token: drop it
                                }
                            }
                        };
                        if let Err(e) = r {
                            tracing::debug!(error = %e, "connection error");
                        }
                    });
                }
                Err(e) => tracing::warn!(error = %e, "accept failed"),
            },
            _ = state.shutdown.notified() => break,
            _ = tokio::signal::ctrl_c() => break,
            _ = &mut terminate => break,
        }
    }
    let _ = std::fs::remove_file(&opts.socket);
    drop(lock_file);
    tracing::info!("rmad stopped");
    Ok(ServeOutcome::Stopped)
}

/// Per-connection state: the run this connection leads, if any.
struct Conn {
    id: u64,
    lead: Option<(String, String)>,
}

/// SIGTERM on Unix; never fires on Windows (ctrl-c and Shutdown still work).
fn terminate_signal() -> Result<impl std::future::Future<Output = ()>> {
    #[cfg(unix)]
    {
        let mut s = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        Ok(async move {
            s.recv().await;
        })
    }
    #[cfg(windows)]
    {
        Ok(std::future::pending::<()>())
    }
}

enum Accepted {
    #[cfg(unix)]
    Unix(tokio::net::UnixStream),
    #[cfg(windows)]
    Tcp(tokio::net::TcpStream, Arc<String>),
}

/// Unix socket (mode 0600), or on Windows loopback TCP plus an endpoint file
/// (see `rma_core::transport`).
enum Listener {
    #[cfg(unix)]
    Unix(tokio::net::UnixListener),
    #[cfg(windows)]
    Tcp(tokio::net::TcpListener, Arc<String>),
}

impl Listener {
    async fn bind(path: &std::path::Path) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let l = tokio::net::UnixListener::bind(path)
                .with_context(|| format!("bind {}", path.display()))?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            Ok(Self::Unix(l))
        }
        #[cfg(windows)]
        {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let token = rma_core::transport::new_token();
            let port = l.local_addr()?.port();
            let tmp = path.with_extension("tmp");
            std::fs::write(&tmp, format!("{port} {token}\n"))?;
            std::fs::rename(&tmp, path)?;
            Ok(Self::Tcp(l, Arc::new(token)))
        }
    }

    async fn accept(&self) -> std::io::Result<Accepted> {
        match self {
            #[cfg(unix)]
            Self::Unix(l) => l.accept().await.map(|(s, _)| Accepted::Unix(s)),
            #[cfg(windows)]
            Self::Tcp(l, t) => l.accept().await.map(|(s, _)| {
                let _ = s.set_nodelay(true);
                Accepted::Tcp(s, t.clone())
            }),
        }
    }
}

async fn handle_conn<R, W>(read: R, mut write: W, state: Arc<State>) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut conn = Conn {
        id: state.next_conn.fetch_add(1, Ordering::Relaxed),
        lead: None,
    };
    let mut lines = BufReader::new(read).lines();
    let result = async {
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
                Ok(req) => dispatch(req.op, &state, &mut conn).await,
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
        anyhow::Ok(())
    }
    .await;
    // The leader went away without CacheEnd (crash, Bash timeout): release its waiters.
    if let Some((scope, key)) = conn.lead.take() {
        lock(&state.cache).abandon(&scope, &key, conn.id);
    }
    result
}

/// (status, pointer_saved_bytes, saved_ms, note) recorded in the ledger for a reply.
fn ledger_view(r: &CacheReply) -> (&'static str, u64, u64, Option<String>) {
    match r {
        CacheReply::Hit {
            entry,
            pointer: true,
            ..
        } => {
            let bytes = unb64(&entry.stdout_b64).len() + unb64(&entry.stderr_b64).len();
            ("pointer", bytes as u64, entry.duration_ms, None)
        }
        CacheReply::Hit {
            entry,
            waited: true,
            ..
        } => ("wait", 0, entry.duration_ms, None),
        CacheReply::Hit { entry, .. } => ("hit", 0, entry.duration_ms, None),
        CacheReply::Lead => ("miss", 0, 0, None),
        CacheReply::Bypass { reason } => ("bypass", 0, 0, Some(reason.clone())),
    }
}

fn record(state: &State, b: &CacheBegin, r: &CacheReply) {
    let (status, bytes, ms, note) = ledger_view(r);
    if let Err(e) = lock(&state.store).ledger_cache(
        &b.session_id,
        &b.tool_use_id,
        status,
        bytes,
        ms,
        note.as_deref(),
    ) {
        tracing::warn!(error = %e, "ledger update failed");
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| anyhow::anyhow!("internal: {e}"))?
}

fn respond<T: serde::Serialize>(r: Result<T>) -> Response {
    match r.and_then(|v| Ok(serde_json::to_value(v)?)) {
        Ok(data) => Response::ok(data),
        Err(e) => Response::err(e.to_string()),
    }
}

async fn cache_begin(b: CacheBegin, state: &Arc<State>, conn: &mut Conn) -> Result<CacheReply> {
    if let Some(reason) = b.bypass_reason.clone() {
        let st = state.clone();
        let reply = CacheReply::Bypass { reason };
        let r2 = reply.clone();
        blocking(move || {
            record(&st, &b, &r2);
            Ok(())
        })
        .await?;
        return Ok(reply);
    }
    let st = state.clone();
    let b2 = b.clone();
    let conn_id = conn.id;
    let begun = blocking(move || {
        let mut cache = lock(&st.cache);
        let store = lock(&st.store);
        cache.begin(&store, &b2, conn_id, now_ms())
    })
    .await?;
    let reply = match begun {
        Begin::Reply(r) => r,
        Begin::Wait(rx) => {
            let got = rx.await.unwrap_or(None);
            let st = state.clone();
            let b2 = b.clone();
            blocking(move || Ok(lock(&st.cache).after_wait(&b2, got, now_ms()))).await?
        }
    };
    if reply == CacheReply::Lead {
        conn.lead = Some((b.scope_id.clone(), b.key.clone()));
    }
    let st = state.clone();
    let r2 = reply.clone();
    blocking(move || {
        record(&st, &b, &r2);
        Ok(())
    })
    .await?;
    Ok(reply)
}

async fn dispatch(op: Op, state: &Arc<State>, conn: &mut Conn) -> (Response, bool) {
    let st = state.clone();
    let resp = match op {
        Op::Ping => Response::ok(serde_json::json!({
            "pid": std::process::id(),
            "version": env!("CARGO_PKG_VERSION"),
        })),
        Op::Shutdown => return (Response::ok(serde_json::Value::Null), true),
        Op::LedgerPre(e) => respond(blocking(move || lock(&st.store).ledger_pre(&e)).await),
        Op::LedgerPost(e) => respond(blocking(move || lock(&st.store).ledger_post(&e)).await),
        Op::Gain(q) => respond(blocking(move || lock(&st.store).gain(&q)).await),
        Op::CacheBegin(b) => respond(cache_begin(b, state, conn).await),
        Op::CacheEnd(end) => match conn.lead.take() {
            None => Response::err("CacheEnd without a lead on this connection"),
            Some((scope, key)) => {
                let conn_id = conn.id;
                respond(
                    blocking(move || {
                        let mut cache = lock(&st.cache);
                        let store = lock(&st.store);
                        let stored = cache.end(&store, &scope, &key, conn_id, &end, now_ms())?;
                        Ok(serde_json::json!({ "stored": stored }))
                    })
                    .await,
                )
            }
        },
        Op::WriterBegin(w) => {
            lock(&st.cache).writer_begin(&w, now_ms());
            Response::ok(serde_json::Value::Null)
        }
        Op::WriterEnd(w) => {
            lock(&st.cache).writer_end(&w, now_ms());
            Response::ok(serde_json::Value::Null)
        }
        Op::Compacted { session_id } => {
            lock(&st.cache).compacted(&session_id);
            Response::ok(serde_json::Value::Null)
        }
        Op::BudgetCheck(q) => respond(
            blocking(move || {
                let spent = lock(&st.store).spend(&q.session_id, &q.agent, now_ms())?;
                let (level, scope) = rma_core::budget::level(&q.limits, spent, q.is_main);
                let newly = q.notify
                    && level != rma_core::budget::Level::Ok
                    && lock(&st.budget_told).insert((q.session_id.clone(), q.agent.clone(), level));
                Ok(rma_core::protocol::BudgetStatus {
                    agent_tokens: spent.agent,
                    session_tokens: spent.session,
                    global_tokens: spent.global_24h,
                    level,
                    scope,
                    newly,
                })
            })
            .await,
        ),
        Op::BoardPost(mut b) => respond(
            blocking(move || {
                // The board is shared by every agent in the repo: never store secrets in it.
                let (text, n) = rma_core::redact::redact(&b.text);
                b.text = text;
                b.topic = rma_core::redact::redact(&b.topic).0;
                let id = lock(&st.store).board_post(&b, now_ms())?;
                Ok(serde_json::json!({ "id": id, "redacted": n }))
            })
            .await,
        ),
        Op::BoardQuery(q) => respond(blocking(move || lock(&st.store).board_query(&q)).await),
        Op::Recall { entry_id } => respond(
            blocking(move || {
                let e = lock(&st.store).cache_get_by_id(entry_id)?;
                Ok(match e {
                    Some(e) if !e.private => Some(serde_json::json!({
                        "cmd": e.cmd,
                        "stdout": String::from_utf8_lossy(&e.stdout),
                        "stderr": String::from_utf8_lossy(&e.stderr),
                        "exit_code": e.exit_code,
                        "age_ms": now_ms() - e.created_ms,
                    })),
                    _ => None,
                })
            })
            .await,
        ),
        Op::Once { key } => respond(Ok(lock(&st.once).insert(key))),
        Op::ProxyAttribute { tool_use_ids } => {
            respond(blocking(move || lock(&st.store).attribute(&tool_use_ids)).await)
        }
        Op::ProxyUsage(u) => respond(blocking(move || lock(&st.store).proxy_usage(&u)).await),
        Op::ProxyGain(q) => respond(blocking(move || lock(&st.store).proxy_gain(&q)).await),
        Op::ReadCheck(r) => respond(Ok(lock(&st.cache).read_check(&r))),
        Op::PeerBeat(b) => respond(blocking(move || lock(&st.store).peer_beat(&b, now_ms())).await),
        Op::PeerBye { pid } => respond(blocking(move || lock(&st.store).peer_bye(pid)).await),
        Op::PeerList => respond(blocking(move || lock(&st.store).peer_list(now_ms())).await),
        Op::MsgSend(mut m) => respond(
            blocking(move || {
                // Peers may run under different accounts and repos: never relay secrets.
                let (text, redacted) = rma_core::redact::redact(&m.text);
                m.text = text;
                let to = lock(&st.store).msg_send(&m, now_ms())?;
                Ok(rma_core::protocol::MsgSent { to, redacted })
            })
            .await,
        ),
        Op::MsgFetch { pid } => {
            respond(blocking(move || lock(&st.store).msg_fetch(pid, now_ms())).await)
        }
        Op::ReadDelivered(r) => {
            lock(&st.cache).read_delivered(&r, now_ms());
            Response::ok(serde_json::Value::Null)
        }
    };
    (resp, false)
}

/// The `rmad` program (binary in the `rtk-mult-agent` package). Normally started on demand
/// by the hook or by `rtk_mult_agent daemon start`; logs to `<data dir>/rmad.log`
/// (filter with `RMA_LOG`).
pub fn main_entry() -> Result<()> {
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!("rmad {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let cfg = rma_core::Config::load_or_default();
    let log_path = rma_core::paths::log_file();
    if let Some(dir) = log_path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("RMA_LOG")
                .unwrap_or_else(|_| "info".into()),
        )
        .with_ansi(false)
        .with_writer(Mutex::new(log))
        .init();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    // Started detached, so stderr goes nowhere: fatal errors must reach the log.
    match rt.block_on(serve(DaemonOptions::from_config(&cfg))) {
        Ok(ServeOutcome::Stopped) => Ok(()),
        Ok(ServeOutcome::AlreadyRunning) => {
            tracing::debug!("another rmad is running");
            Ok(())
        }
        Err(e) => {
            tracing::error!("rmad failed: {e:#}");
            Err(e)
        }
    }
}
