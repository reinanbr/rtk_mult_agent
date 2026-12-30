//! SQLite store. One connection, owned by the daemon behind a mutex; all access goes
//! through `spawn_blocking`. WAL mode so `rtk_mult_agent gain` can read while the daemon
//! writes.

use anyhow::{Context, Result};
use rma_core::budget::Spent;
use rma_core::protocol::{
    AgentGain, Attribution, GainQuery, LedgerPost, LedgerPre, Msg, MsgSend, Peer, PeerBeat,
    ProxyUsage, UsageGain, PEER_TTL_MS,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

/// Canonical repo root of a cwd (no git spawn), for the per-repo breakdown. A cwd that no
/// longer exists gives `None`: walking up from it could land in an unrelated outer repo.
fn repo_of(cwd: Option<&str>) -> Option<String> {
    let cwd = Path::new(cwd?);
    if !cwd.is_dir() {
        return None;
    }
    let root = rma_core::cachekey::find_repo_root_fast(cwd)?;
    Some(root.canonicalize().unwrap_or(root).display().to_string())
}

const SCHEMA_VERSION: i64 = 8;

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
        }
        let conn = Connection::open(path).with_context(|| path.display().to_string())?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(2))?;
        // In-memory databases report "memory"; ignore the returned mode.
        let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")?;
        let store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> Result<()> {
        let version: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            anyhow::bail!(
                "database schema v{version} is newer than this rmad (v{SCHEMA_VERSION}); upgrade rtk_mult_agent"
            );
        }
        if version < 1 {
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS ledger (
                    id            INTEGER PRIMARY KEY,
                    ts_ms         INTEGER NOT NULL,
                    session_id    TEXT    NOT NULL,
                    agent         TEXT    NOT NULL,
                    agent_type    TEXT,
                    tool_use_id   TEXT    NOT NULL,
                    tool_name     TEXT    NOT NULL,
                    cwd           TEXT,
                    original_cmd  TEXT,
                    final_cmd     TEXT,
                    rtk_rewritten INTEGER NOT NULL DEFAULT 0,
                    cache_status  TEXT    NOT NULL DEFAULT 'bypass',
                    pre_ts_ms     INTEGER,
                    post_ts_ms    INTEGER,
                    output_bytes  INTEGER,
                    raw_bytes     INTEGER,
                    duration_ms   INTEGER,
                    failed        INTEGER NOT NULL DEFAULT 0,
                    UNIQUE (session_id, tool_use_id)
                );
                CREATE INDEX IF NOT EXISTS ledger_session_agent ON ledger (session_id, agent);
                CREATE INDEX IF NOT EXISTS ledger_ts ON ledger (ts_ms);
                PRAGMA user_version = 1;",
            )?;
        }
        if version < 2 {
            self.conn.execute_batch(
                "ALTER TABLE ledger ADD COLUMN pointer_saved_bytes INTEGER NOT NULL DEFAULT 0;
                ALTER TABLE ledger ADD COLUMN saved_ms INTEGER NOT NULL DEFAULT 0;
                ALTER TABLE ledger ADD COLUMN cache_note TEXT;
                CREATE TABLE IF NOT EXISTS cache_entries (
                    id                  INTEGER PRIMARY KEY,
                    scope               TEXT    NOT NULL,
                    key                 TEXT    NOT NULL,
                    repo                TEXT    NOT NULL,
                    epoch               INTEGER NOT NULL,
                    cmd                 TEXT    NOT NULL,
                    stdout              BLOB    NOT NULL,
                    stderr              BLOB    NOT NULL,
                    exit_code           INTEGER NOT NULL,
                    producer_session    TEXT    NOT NULL,
                    producer_agent      TEXT    NOT NULL,
                    producer_agent_type TEXT,
                    created_ms          INTEGER NOT NULL,
                    duration_ms         INTEGER NOT NULL,
                    UNIQUE (scope, key)
                );
                CREATE INDEX IF NOT EXISTS cache_created ON cache_entries (created_ms);
                PRAGMA user_version = 2;",
            )?;
        }
        if version < 3 {
            self.conn.execute_batch(
                "ALTER TABLE ledger ADD COLUMN rtk_status TEXT;
                ALTER TABLE ledger ADD COLUMN rtk_rows INTEGER NOT NULL DEFAULT 0;
                ALTER TABLE ledger ADD COLUMN rtk_input_tokens INTEGER NOT NULL DEFAULT 0;
                ALTER TABLE ledger ADD COLUMN rtk_output_tokens INTEGER NOT NULL DEFAULT 0;
                ALTER TABLE ledger ADD COLUMN rtk_saved_tokens INTEGER NOT NULL DEFAULT 0;
                CREATE INDEX IF NOT EXISTS ledger_session_agent ON ledger (session_id, agent);
                PRAGMA user_version = 3;",
            )?;
        }
        if version < 4 {
            self.conn.execute_batch(
                "ALTER TABLE cache_entries ADD COLUMN private INTEGER NOT NULL DEFAULT 0;
                CREATE TABLE IF NOT EXISTS board (
                    id         INTEGER PRIMARY KEY,
                    ts_ms      INTEGER NOT NULL,
                    repo       TEXT    NOT NULL,
                    session_id TEXT,
                    author     TEXT    NOT NULL,
                    topic      TEXT    NOT NULL,
                    text       TEXT    NOT NULL
                );
                CREATE INDEX IF NOT EXISTS board_repo_ts ON board (repo, ts_ms);
                PRAGMA user_version = 4;",
            )?;
        }
        if version < 5 {
            // One Bash call can hold several `rma exec` segments (read-only chains).
            self.conn.execute_batch(
                "ALTER TABLE ledger ADD COLUMN cache_segments INTEGER NOT NULL DEFAULT 0;
                ALTER TABLE ledger ADD COLUMN served_segments INTEGER NOT NULL DEFAULT 0;
                PRAGMA user_version = 5;",
            )?;
        }
        if version < 6 {
            // Repository of each call, for `gain --by-repo` (M7). Old rows: from cwd.
            self.conn.execute_batch(
                "ALTER TABLE ledger ADD COLUMN repo TEXT;
                CREATE INDEX IF NOT EXISTS ledger_repo ON ledger (repo);
                PRAGMA user_version = 6;",
            )?;
            let cwds: Vec<String> = self
                .conn
                .prepare("SELECT DISTINCT cwd FROM ledger WHERE cwd IS NOT NULL")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for cwd in cwds {
                self.conn.execute(
                    "UPDATE ledger SET repo = ?2 WHERE cwd = ?1",
                    params![cwd, repo_of(Some(&cwd))],
                )?;
            }
        }
        if version < 7 {
            // Phase 2 proxy: real `usage` per model request.
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS proxy_usage (
                    id                    INTEGER PRIMARY KEY,
                    ts_ms                 INTEGER NOT NULL,
                    attribution           TEXT    NOT NULL,
                    session_id            TEXT,
                    agent                 TEXT,
                    agent_type            TEXT,
                    repo                  TEXT,
                    path                  TEXT    NOT NULL,
                    model                 TEXT,
                    routed_from           TEXT,
                    status                INTEGER NOT NULL,
                    input_tokens          INTEGER NOT NULL,
                    cache_creation_tokens INTEGER NOT NULL,
                    cache_read_tokens     INTEGER NOT NULL,
                    output_tokens         INTEGER NOT NULL,
                    dedup_saved_bytes     INTEGER NOT NULL,
                    dedup_blocks          INTEGER NOT NULL,
                    request_bytes         INTEGER NOT NULL,
                    duration_ms           INTEGER NOT NULL
                );
                CREATE INDEX IF NOT EXISTS proxy_usage_ts ON proxy_usage (ts_ms);
                CREATE INDEX IF NOT EXISTS ledger_tool_use ON ledger (tool_use_id);
                PRAGMA user_version = 7;",
            )?;
        }
        if version < 8 {
            // Peers (one row per Claude Code process, any account) and their messages.
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS peers (
                    pid          INTEGER PRIMARY KEY,
                    session_id   TEXT,
                    account      TEXT    NOT NULL,
                    cwd          TEXT,
                    push         INTEGER NOT NULL,
                    started_ms   INTEGER NOT NULL,
                    last_seen_ms INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS messages (
                    id           INTEGER PRIMARY KEY,
                    ts_ms        INTEGER NOT NULL,
                    to_pid       INTEGER NOT NULL,
                    to_started   INTEGER NOT NULL,
                    sender       TEXT    NOT NULL,
                    text         TEXT    NOT NULL,
                    delivered_ms INTEGER
                );
                CREATE INDEX IF NOT EXISTS messages_to ON messages (to_pid, delivered_ms);
                PRAGMA user_version = 8;",
            )?;
        }
        Ok(())
    }

    pub fn cache_get(&self, scope: &str, key: &str) -> Result<Option<Entry>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, repo, epoch, cmd, stdout, stderr, exit_code, producer_session,
                        producer_agent, producer_agent_type, created_ms, duration_ms, private
                 FROM cache_entries WHERE scope = ?1 AND key = ?2",
                [scope, key],
                entry_row,
            )
            .optional()?)
    }

    pub fn cache_get_by_id(&self, id: i64) -> Result<Option<Entry>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, repo, epoch, cmd, stdout, stderr, exit_code, producer_session,
                        producer_agent, producer_agent_type, created_ms, duration_ms, private
                 FROM cache_entries WHERE id = ?1",
                [id],
                entry_row,
            )
            .optional()?)
    }

    pub fn board_post(&self, p: &rma_core::protocol::BoardPost, ts_ms: i64) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO board (ts_ms, repo, session_id, author, topic, text)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![ts_ms, p.repo, p.session_id, p.author, p.topic, p.text],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Newest first.
    pub fn board_query(
        &self,
        q: &rma_core::protocol::BoardQuery,
    ) -> Result<Vec<rma_core::protocol::BoardEntry>> {
        let like = q.contains.as_ref().map(|c| {
            format!(
                "%{}%",
                c.to_lowercase().replace('%', "\\%").replace('_', "\\_")
            )
        });
        let mut stmt = self.conn.prepare(
            "SELECT id, ts_ms, author, topic, text FROM board
             WHERE repo = ?1 AND (?2 IS NULL OR topic = ?2)
               AND (?3 IS NULL OR lower(topic) LIKE ?3 ESCAPE '\\' OR lower(text) LIKE ?3 ESCAPE '\\')
             ORDER BY ts_ms DESC, id DESC LIMIT ?4",
        )?;
        let limit = if q.limit == 0 { 20 } else { q.limit.min(200) };
        let rows = stmt.query_map(params![q.repo, q.topic, like, limit], |r| {
            Ok(rma_core::protocol::BoardEntry {
                id: r.get(0)?,
                ts_ms: r.get(1)?,
                author: r.get(2)?,
                topic: r.get(3)?,
                text: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

// ---------------------------------------------------------------- peers

const PEER_COLS: &str = "pid, session_id, account, cwd, push, started_ms, last_seen_ms";

fn peer_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Peer> {
    let pid: u32 = r.get(0)?;
    let account: String = r.get(2)?;
    Ok(Peer {
        id: format!("{account}:{pid}"),
        pid,
        session_id: r.get(1)?,
        account,
        cwd: r.get(3)?,
        push: r.get(4)?,
        started_ms: r.get(5)?,
        last_seen_ms: r.get(6)?,
    })
}

impl Store {
    /// Upsert a live peer. A pid seen again after its TTL is a new process (pid reuse):
    /// it gets a new `started_ms`, so messages queued for the old one are not delivered.
    pub fn peer_beat(&self, b: &PeerBeat, now_ms: i64) -> Result<Peer> {
        self.conn.execute(
            "INSERT INTO peers (pid, session_id, account, cwd, push, started_ms, last_seen_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
             ON CONFLICT (pid) DO UPDATE SET
               session_id = COALESCE(excluded.session_id, peers.session_id),
               account = excluded.account,
               cwd = COALESCE(excluded.cwd, peers.cwd),
               push = excluded.push,
               started_ms = CASE WHEN peers.last_seen_ms < ?7 OR peers.account <> excluded.account
                                 THEN excluded.started_ms ELSE peers.started_ms END,
               last_seen_ms = excluded.last_seen_ms",
            params![
                b.pid,
                b.session_id,
                b.account,
                b.cwd,
                b.push,
                now_ms,
                now_ms - PEER_TTL_MS
            ],
        )?;
        Ok(self.conn.query_row(
            &format!("SELECT {PEER_COLS} FROM peers WHERE pid = ?1"),
            [b.pid],
            peer_row,
        )?)
    }

    pub fn peer_bye(&self, pid: u32) -> Result<()> {
        self.conn
            .execute("DELETE FROM peers WHERE pid = ?1", [pid])?;
        Ok(())
    }

    /// Live peers, oldest first. Also forgets dead peers and old messages.
    pub fn peer_list(&self, now_ms: i64) -> Result<Vec<Peer>> {
        self.conn.execute(
            "DELETE FROM peers WHERE last_seen_ms < ?1",
            [now_ms - PEER_TTL_MS],
        )?;
        self.conn.execute(
            "DELETE FROM messages WHERE ts_ms < ?1",
            [now_ms - MSG_KEEP_MS],
        )?;
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {PEER_COLS} FROM peers ORDER BY started_ms, pid"
        ))?;
        let rows = stmt.query_map([], peer_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Queue `m` for every live peer that `m.to` names (never the sender itself).
    pub fn msg_send(&self, m: &MsgSend, now_ms: i64) -> Result<Vec<String>> {
        let peers = self.peer_list(now_ms)?;
        let from = match m.from_pid {
            Some(pid) => peers
                .iter()
                .find(|p| p.pid == pid)
                .map(|p| p.id.clone())
                .unwrap_or_else(|| format!("?:{pid}")),
            None => "you".to_string(),
        };
        let to: Vec<&Peer> = resolve(&m.to, &peers)
            .into_iter()
            .filter(|p| Some(p.pid) != m.from_pid)
            .collect();
        for p in &to {
            self.conn.execute(
                "INSERT INTO messages (ts_ms, to_pid, to_started, sender, text)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![now_ms, p.pid, p.started_ms, from, m.text],
            )?;
        }
        Ok(to.iter().map(|p| p.id.clone()).collect())
    }

    /// Undelivered messages for the current process behind `pid`, marked delivered.
    pub fn msg_fetch(&self, pid: u32, now_ms: i64) -> Result<Vec<Msg>> {
        let started: Option<i64> = self
            .conn
            .query_row("SELECT started_ms FROM peers WHERE pid = ?1", [pid], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(started) = started else {
            return Ok(Vec::new());
        };
        let tx = self.conn.unchecked_transaction()?;
        let msgs: Vec<Msg> = {
            let mut stmt = tx.prepare(
                "SELECT id, ts_ms, sender, text FROM messages
                 WHERE to_pid = ?1 AND to_started = ?2 AND delivered_ms IS NULL
                 ORDER BY id",
            )?;
            let rows = stmt.query_map(params![pid, started], |r| {
                Ok(Msg {
                    id: r.get(0)?,
                    ts_ms: r.get(1)?,
                    from: r.get(2)?,
                    text: r.get(3)?,
                })
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if let Some(last) = msgs.last() {
            tx.execute(
                "UPDATE messages SET delivered_ms = ?1
                 WHERE to_pid = ?2 AND to_started = ?3 AND delivered_ms IS NULL AND id <= ?4",
                params![now_ms, pid, started, last.id],
            )?;
        }
        tx.commit()?;
        Ok(msgs)
    }
}

/// Undelivered messages are dropped after a day.
const MSG_KEEP_MS: i64 = 86_400_000;

/// Peers named by `to`: `*`/`all`, a peer id, a pid, an account, or a session id prefix
/// (4+ characters). The first form that matches anything wins.
pub fn resolve<'a>(to: &str, peers: &'a [Peer]) -> Vec<&'a Peer> {
    let to = to.trim();
    if to == "*" || to.eq_ignore_ascii_case("all") {
        return peers.iter().collect();
    }
    let by =
        |f: &dyn Fn(&Peer) -> bool| -> Vec<&'a Peer> { peers.iter().filter(|p| f(p)).collect() };
    for found in [
        by(&|p| p.id == to),
        by(&|p| to.parse::<u32>() == Ok(p.pid)),
        by(&|p| p.account == to),
        if to.len() >= 4 {
            by(&|p| p.session_id.as_deref().is_some_and(|s| s.starts_with(to)))
        } else {
            Vec::new()
        },
    ] {
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

fn entry_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    {
        {
            Ok(Entry {
                id: r.get(0)?,
                repo: r.get(1)?,
                epoch: r.get::<_, i64>(2)? as u64,
                cmd: r.get(3)?,
                stdout: r.get(4)?,
                stderr: r.get(5)?,
                exit_code: r.get(6)?,
                producer_session: r.get(7)?,
                producer_agent: r.get(8)?,
                producer_agent_type: r.get(9)?,
                created_ms: r.get(10)?,
                duration_ms: r.get::<_, i64>(11)? as u64,
                private: r.get(12)?,
            })
        }
    }
}

impl Store {
    /// Insert or replace the entry for (scope, key); returns its id.
    pub fn cache_put(&self, scope: &str, key: &str, e: &Entry) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO cache_entries (scope, key, repo, epoch, cmd, stdout, stderr, exit_code,
                 producer_session, producer_agent, producer_agent_type, created_ms, duration_ms,
                 private)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
             ON CONFLICT (scope, key) DO UPDATE SET
                 repo = excluded.repo, epoch = excluded.epoch, cmd = excluded.cmd,
                 stdout = excluded.stdout, stderr = excluded.stderr,
                 exit_code = excluded.exit_code, producer_session = excluded.producer_session,
                 producer_agent = excluded.producer_agent,
                 producer_agent_type = excluded.producer_agent_type,
                 created_ms = excluded.created_ms, duration_ms = excluded.duration_ms,
                 private = excluded.private",
            params![
                scope,
                key,
                e.repo,
                e.epoch as i64,
                e.cmd,
                e.stdout,
                e.stderr,
                e.exit_code,
                e.producer_session,
                e.producer_agent,
                e.producer_agent_type,
                e.created_ms,
                e.duration_ms as i64,
                e.private,
            ],
        )?;
        Ok(self.conn.query_row(
            "SELECT id FROM cache_entries WHERE scope = ?1 AND key = ?2",
            [scope, key],
            |r| r.get(0),
        )?)
    }

    pub fn cache_delete(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM cache_entries WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Drop entries older than `max_age_ms`, then keep at most `max_entries` newest.
    pub fn cache_sweep(&self, now_ms: i64, max_age_ms: i64, max_entries: i64) -> Result<usize> {
        let mut n = self.conn.execute(
            "DELETE FROM cache_entries WHERE created_ms < ?1",
            [now_ms - max_age_ms],
        )?;
        n += self.conn.execute(
            "DELETE FROM cache_entries WHERE id NOT IN
                 (SELECT id FROM cache_entries ORDER BY created_ms DESC LIMIT ?1)",
            [max_entries],
        )?;
        Ok(n)
    }

    /// Entries are only valid for the daemon run that created them (epochs live in memory).
    pub fn cache_clear(&self) -> Result<()> {
        self.conn.execute("DELETE FROM cache_entries", [])?;
        Ok(())
    }

    pub fn cache_count(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM cache_entries", [], |r| r.get(0))?)
    }

    /// Record how `rma exec` served a ledger row.
    pub fn ledger_cache(
        &self,
        session_id: &str,
        tool_use_id: &str,
        status: &str,
        pointer_saved_bytes: u64,
        saved_ms: u64,
        note: Option<&str>,
    ) -> Result<()> {
        // Several segments of one call report here: the most useful status wins
        // (pointer > hit > wait > miss > bypass), savings add up.
        self.conn.execute(
            "UPDATE ledger SET
                 cache_status = CASE WHEN cache_segments = 0
                     OR (CASE ?3 WHEN 'pointer' THEN 4 WHEN 'hit' THEN 3 WHEN 'wait' THEN 2
                                 WHEN 'miss' THEN 1 ELSE 0 END)
                      >= (CASE cache_status WHEN 'pointer' THEN 4 WHEN 'hit' THEN 3
                                 WHEN 'wait' THEN 2 WHEN 'miss' THEN 1 ELSE 0 END)
                     THEN ?3 ELSE cache_status END,
                 pointer_saved_bytes = pointer_saved_bytes + ?4,
                 saved_ms = saved_ms + ?5,
                 cache_note = COALESCE(?6, cache_note),
                 cache_segments = cache_segments + 1,
                 served_segments = served_segments + (?3 IN ('hit', 'pointer', 'wait'))
             WHERE session_id = ?1 AND tool_use_id = ?2",
            params![
                session_id,
                tool_use_id,
                status,
                pointer_saved_bytes as i64,
                saved_ms as i64,
                note
            ],
        )?;
        Ok(())
    }

    /// Record what the agent asked for (PreToolUse). If PostToolUse arrived first (daemon
    /// restarted in between), fill in the pre-call fields of the existing row.
    pub fn ledger_pre(&self, e: &LedgerPre) -> Result<()> {
        self.conn.execute(
            "INSERT INTO ledger (ts_ms, session_id, agent, agent_type, tool_use_id, tool_name, cwd,
                                 original_cmd, final_cmd, rtk_rewritten, cache_status, pre_ts_ms, cache_note, repo)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?1, ?12, ?13)
             ON CONFLICT (session_id, tool_use_id) DO UPDATE SET
                 cwd = excluded.cwd,
                 original_cmd = excluded.original_cmd,
                 final_cmd = COALESCE(ledger.final_cmd, excluded.final_cmd),
                 rtk_rewritten = excluded.rtk_rewritten,
                 cache_status = excluded.cache_status,
                 pre_ts_ms = excluded.pre_ts_ms,
                 cache_note = COALESCE(excluded.cache_note, ledger.cache_note),
                 repo = COALESCE(excluded.repo, ledger.repo)",
            params![
                e.ts_ms,
                e.session_id,
                e.agent,
                e.agent_type,
                e.tool_use_id,
                e.tool_name,
                e.cwd,
                e.original_cmd,
                e.final_cmd,
                e.rtk_rewritten,
                e.cache_status,
                e.note,
                repo_of(e.cwd.as_deref()),
            ],
        )?;
        Ok(())
    }

    /// Record what the agent received (PostToolUse / PostToolUseFailure).
    pub fn ledger_post(&self, e: &LedgerPost) -> Result<()> {
        self.conn.execute(
            "INSERT INTO ledger (ts_ms, session_id, agent, agent_type, tool_use_id, tool_name,
                                 final_cmd, post_ts_ms, output_bytes, duration_ms, failed, cwd, repo)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?1, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT (session_id, tool_use_id) DO UPDATE SET
                 final_cmd = COALESCE(ledger.final_cmd, excluded.final_cmd),
                 post_ts_ms = excluded.post_ts_ms,
                 output_bytes = excluded.output_bytes,
                 duration_ms = excluded.duration_ms,
                 failed = excluded.failed,
                 cwd = COALESCE(ledger.cwd, excluded.cwd),
                 repo = COALESCE(ledger.repo, excluded.repo)",
            params![
                e.ts_ms,
                e.session_id,
                e.agent,
                e.agent_type,
                e.tool_use_id,
                e.tool_name,
                e.final_cmd,
                e.output_bytes.map(|b| b as i64),
                e.duration_ms.map(|d| d as i64),
                e.failed,
                e.cwd,
                repo_of(e.cwd.as_deref()),
            ],
        )?;
        Ok(())
    }

    /// Estimated tokens of tool output received by (session, agent) and by the session.
    /// Tool output received (estimated tokens): by the agent, its session, and by every
    /// session over the 24 hours before `now_ms` (global budget).
    pub fn spend(&self, session_id: &str, agent: &str, now_ms: i64) -> Result<Spent> {
        let (a, s): (i64, i64) = self.conn.query_row(
            "SELECT COALESCE(SUM(CASE WHEN agent = ?2 THEN output_bytes END), 0),
                    COALESCE(SUM(output_bytes), 0)
             FROM ledger WHERE session_id = ?1",
            params![session_id, agent],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let g: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(output_bytes), 0) FROM ledger WHERE ts_ms >= ?1",
            params![now_ms - rma_core::budget::GLOBAL_WINDOW_MS],
            |r| r.get(0),
        )?;
        let t = |b: i64| rma_core::estimate_tokens(b.max(0) as u64);
        Ok(Spent {
            agent: t(a),
            session: t(s),
            global_24h: t(g),
        })
    }

    /// Correlate finished Bash calls with RTK's history.db (read-only, best effort).
    /// Returns how many ledger rows were settled.
    pub fn reconcile_rtk(&self, rtk_db: &Path, now_ms: i64) -> Result<usize> {
        use crate::rtk_history::{correlate, read_rows, Call, SLACK_AFTER_MS, SLACK_BEFORE_MS};
        // Settle calls finished a few seconds ago (RTK may still be writing its row).
        let settle_before = now_ms - 5_000;
        // Calls served by the rma cache never ran rtk: settle them, and keep them out of
        // the candidates (they would make real matches look ambiguous).
        let cached = self.conn.execute(
            "UPDATE ledger SET rtk_status = 'cached'
             WHERE rtk_status IS NULL AND tool_name = 'Bash'
               AND cache_status IN ('hit', 'pointer', 'wait')
               AND post_ts_ms IS NOT NULL AND post_ts_ms < ?1",
            [settle_before],
        )?;
        let mut pend = self.conn.prepare(
            "SELECT MIN(pre_ts_ms), MAX(post_ts_ms) FROM ledger
             WHERE rtk_status IS NULL AND tool_name = 'Bash' AND cwd IS NOT NULL
               AND pre_ts_ms IS NOT NULL AND post_ts_ms IS NOT NULL AND post_ts_ms < ?1
               AND COALESCE(cache_status, '') NOT IN ('hit', 'pointer', 'wait')",
        )?;
        let (lo, hi): (Option<i64>, Option<i64>) =
            pend.query_row([settle_before], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let (Some(lo), Some(hi)) = (lo, hi) else {
            return Ok(cached);
        };
        let (from, to) = (lo - SLACK_BEFORE_MS, hi + SLACK_AFTER_MS);
        // Every Bash call overlapping the window is a candidate (settled or not), so a
        // row is never attributed when another call could also have produced it.
        let mut stmt = self.conn.prepare(
            "SELECT id, cwd, pre_ts_ms, post_ts_ms, original_cmd, final_cmd, rtk_status
             FROM ledger
             WHERE tool_name = 'Bash' AND cwd IS NOT NULL AND pre_ts_ms IS NOT NULL
               AND COALESCE(cache_status, '') NOT IN ('hit', 'pointer', 'wait')
               AND pre_ts_ms <= ?2 AND COALESCE(post_ts_ms, ?3) >= ?1",
        )?;
        let mut calls = Vec::new();
        let mut pending = Vec::new();
        let rows = stmt.query_map(params![from, to, now_ms], |r| {
            Ok((
                Call {
                    id: r.get(0)?,
                    cwd: r.get(1)?,
                    pre_ts_ms: r.get(2)?,
                    post_ts_ms: r.get(3)?,
                    cmds: [
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                    ]
                    .into_iter()
                    .flatten()
                    .collect(),
                },
                r.get::<_, Option<String>>(6)?,
            ))
        })?;
        for row in rows {
            let (c, status) = row?;
            if status.is_none() && c.post_ts_ms.is_some_and(|p| p < settle_before) {
                pending.push(c.id);
            }
            calls.push(c);
        }
        let mut cwds: Vec<String> = calls.iter().map(|c| c.cwd.clone()).collect();
        cwds.sort();
        cwds.dedup();
        let rtk_rows = if rtk_db.is_file() {
            read_rows(rtk_db, &cwds, from, to)?
        } else {
            vec![]
        };
        let out = correlate(&calls, &rtk_rows, now_ms);
        let tx = self.conn.unchecked_transaction()?;
        for id in &pending {
            let o = &out[id];
            tx.execute(
                "UPDATE ledger SET rtk_status = ?2, rtk_rows = ?3, rtk_input_tokens = ?4,
                     rtk_output_tokens = ?5, rtk_saved_tokens = ?6 WHERE id = ?1",
                params![
                    id,
                    o.status(),
                    o.rows as i64,
                    o.input_tokens as i64,
                    o.output_tokens as i64,
                    o.saved_tokens as i64
                ],
            )?;
        }
        tx.commit()?;
        Ok(pending.len() + cached)
    }

    /// The newest ledger row for any of these tool_use ids (proxy attribution).
    pub fn attribute(&self, ids: &[String]) -> Result<Option<Attribution>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT session_id, agent, agent_type, repo FROM ledger
             WHERE tool_use_id = ?1 ORDER BY id DESC LIMIT 1",
        )?;
        for id in ids.iter().take(64) {
            let row = stmt
                .query_row(params![id], |r| {
                    Ok(Attribution {
                        session_id: r.get(0)?,
                        agent: r.get(1)?,
                        agent_type: r.get(2)?,
                        repo: r.get(3)?,
                    })
                })
                .optional()?;
            if row.is_some() {
                return Ok(row);
            }
        }
        Ok(None)
    }

    pub fn proxy_usage(&self, u: &ProxyUsage) -> Result<()> {
        self.conn.execute(
            "INSERT INTO proxy_usage (ts_ms, attribution, session_id, agent, agent_type, repo,
                path, model, routed_from, status, input_tokens, cache_creation_tokens,
                cache_read_tokens, output_tokens, dedup_saved_bytes, dedup_blocks,
                request_bytes, duration_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            params![
                u.ts_ms,
                u.attribution,
                u.session_id,
                u.agent,
                u.agent_type,
                u.repo,
                u.path,
                u.model,
                u.routed_from,
                u.status,
                u.input_tokens as i64,
                u.cache_creation_tokens as i64,
                u.cache_read_tokens as i64,
                u.output_tokens as i64,
                u.dedup_saved_bytes as i64,
                u.dedup_blocks as i64,
                u.request_bytes as i64,
                u.duration_ms as i64
            ],
        )?;
        Ok(())
    }

    pub fn proxy_gain(&self, q: &GainQuery) -> Result<Vec<UsageGain>> {
        let repo = if q.by_repo { "repo" } else { "NULL" };
        let mut stmt = self.conn.prepare(&format!(
            "SELECT session_id, agent, MAX(agent_type), {repo}, COUNT(*), SUM(input_tokens),
                    SUM(cache_creation_tokens), SUM(cache_read_tokens), SUM(output_tokens),
                    SUM(dedup_saved_bytes), SUM(dedup_blocks), SUM(routed_from IS NOT NULL),
                    SUM(status >= 400)
             FROM proxy_usage
             WHERE (?1 IS NULL OR session_id = ?1) AND (?2 IS NULL OR ts_ms >= ?2)
             GROUP BY session_id, agent, {repo}
             ORDER BY MIN(ts_ms)"
        ))?;
        let rows = stmt
            .query_map(params![q.session_id, q.since_ms], |r| {
                let n = |i: usize| r.get::<_, Option<i64>>(i).map(|v| v.unwrap_or(0) as u64);
                Ok(UsageGain {
                    session_id: r.get(0)?,
                    agent: r.get(1)?,
                    agent_type: r.get(2)?,
                    repo: r.get(3)?,
                    requests: n(4)?,
                    input_tokens: n(5)?,
                    cache_creation_tokens: n(6)?,
                    cache_read_tokens: n(7)?,
                    output_tokens: n(8)?,
                    dedup_saved_bytes: n(9)?,
                    dedup_blocks: n(10)?,
                    routed: n(11)?,
                    errors: n(12)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn gain(&self, q: &GainQuery) -> Result<Vec<AgentGain>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT session_id, agent, MAX(agent_type), COUNT(*), SUM(rtk_rewritten),
                    SUM(COALESCE(output_bytes, 0)), SUM(tool_name = 'Read'),
                    SUM(cache_status IN ('hit', 'pointer', 'wait')), MIN(ts_ms), MAX(ts_ms),
                    SUM(pointer_saved_bytes), SUM(saved_ms),
                    SUM(rtk_status = 'matched'), SUM(rtk_status = 'ambiguous'),
                    SUM(CASE WHEN rtk_status = 'matched' THEN rtk_input_tokens ELSE 0 END),
                    SUM(CASE WHEN rtk_status = 'matched' THEN rtk_output_tokens ELSE 0 END),
                    SUM(CASE WHEN rtk_status = 'matched' THEN rtk_saved_tokens ELSE 0 END),
                    SUM(rtk_status = 'cached'),
                    SUM(cache_segments), SUM(served_segments), {repo_col}
             FROM ledger
             WHERE (?1 IS NULL OR session_id = ?1) AND (?2 IS NULL OR ts_ms >= ?2)
             GROUP BY {group}session_id, agent
             ORDER BY MIN(ts_ms)",
            repo_col = if q.by_repo { "repo" } else { "NULL" },
            group = if q.by_repo { "repo, " } else { "" },
        ))?;
        let rows = stmt.query_map(params![q.session_id, q.since_ms], |r| {
            Ok(AgentGain {
                session_id: r.get(0)?,
                agent: r.get(1)?,
                agent_type: r.get(2)?,
                calls: r.get::<_, i64>(3)? as u64,
                rtk_rewritten_calls: r.get::<_, i64>(4)? as u64,
                output_bytes: r.get::<_, i64>(5)? as u64,
                read_calls: r.get::<_, i64>(6)? as u64,
                cache_hits: r.get::<_, i64>(7)? as u64,
                first_ts_ms: r.get(8)?,
                last_ts_ms: r.get(9)?,
                pointer_saved_bytes: r.get::<_, i64>(10)? as u64,
                saved_ms: r.get::<_, i64>(11)? as u64,
                rtk_matched_calls: r.get::<_, Option<i64>>(12)?.unwrap_or(0) as u64,
                rtk_ambiguous_calls: r.get::<_, Option<i64>>(13)?.unwrap_or(0) as u64,
                rtk_input_tokens: r.get::<_, i64>(14)? as u64,
                rtk_output_tokens: r.get::<_, i64>(15)? as u64,
                rtk_saved_tokens: r.get::<_, i64>(16)? as u64,
                rtk_cached_calls: r.get::<_, Option<i64>>(17)?.unwrap_or(0) as u64,
                cache_segments: r.get::<_, i64>(18)? as u64,
                served_segments: r.get::<_, i64>(19)? as u64,
                repo: r.get(20)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Why Bash calls ran uncached: `(cache_note, count)`, most frequent first. Same
    /// session/time filter as [`Store::gain`]; calls without a note count as `unknown`.
    pub fn bypass_reasons(&self, q: &GainQuery) -> Result<Vec<(String, u64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT COALESCE(cache_note, 'unknown'), COUNT(*)
             FROM ledger
             WHERE tool_name = 'Bash' AND cache_status = 'bypass'
               AND (?1 IS NULL OR session_id = ?1) AND (?2 IS NULL OR ts_ms >= ?2)
             GROUP BY 1
             ORDER BY 2 DESC, 1",
        )?;
        let rows = stmt.query_map(params![q.session_id, q.since_ms], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Delete ledger rows older than `days` (0 = keep). Returns rows deleted.
    pub fn prune(&self, days: u64, now_ms: i64) -> Result<usize> {
        if days == 0 {
            return Ok(0);
        }
        let cutoff = now_ms - (days as i64) * 86_400_000;
        Ok(self
            .conn
            .execute("DELETE FROM ledger WHERE ts_ms < ?1", [cutoff])?)
    }

    /// Test/debug helper.
    pub fn ledger_row(&self, session_id: &str, tool_use_id: &str) -> Result<Option<LedgerRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT agent, original_cmd, final_cmd, output_bytes, rtk_rewritten, cache_status
                 FROM ledger WHERE session_id = ?1 AND tool_use_id = ?2",
                [session_id, tool_use_id],
                |r| {
                    Ok(LedgerRow {
                        agent: r.get(0)?,
                        original_cmd: r.get(1)?,
                        final_cmd: r.get(2)?,
                        output_bytes: r.get::<_, Option<i64>>(3)?.map(|b| b as u64),
                        rtk_rewritten: r.get(4)?,
                        cache_status: r.get(5)?,
                    })
                },
            )
            .optional()?)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: i64,
    pub repo: String,
    pub epoch: u64,
    pub cmd: String,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: i32,
    pub producer_session: String,
    pub producer_agent: String,
    pub producer_agent_type: Option<String>,
    pub created_ms: i64,
    pub duration_ms: u64,
    /// Output looked like it contains secrets: served only to the agent that produced it.
    pub private: bool,
}

#[derive(Debug, PartialEq)]
pub struct LedgerRow {
    pub agent: String,
    pub original_cmd: Option<String>,
    pub final_cmd: Option<String>,
    pub output_bytes: Option<u64>,
    pub rtk_rewritten: bool,
    pub cache_status: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pre(session: &str, agent: &str, tool_use: &str, ts: i64) -> LedgerPre {
        LedgerPre {
            ts_ms: ts,
            session_id: session.into(),
            agent: agent.into(),
            tool_use_id: tool_use.into(),
            tool_name: "Bash".into(),
            original_cmd: Some("git status".into()),
            final_cmd: Some("rtk git status".into()),
            rtk_rewritten: true,
            cache_status: "bypass".into(),
            ..Default::default()
        }
    }

    fn post(session: &str, agent: &str, tool_use: &str, bytes: u64, ts: i64) -> LedgerPost {
        LedgerPost {
            ts_ms: ts,
            session_id: session.into(),
            agent: agent.into(),
            tool_use_id: tool_use.into(),
            tool_name: "Bash".into(),
            final_cmd: Some("rtk git status".into()),
            output_bytes: Some(bytes),
            ..Default::default()
        }
    }

    #[test]
    fn pre_then_post_fills_one_row() {
        let s = Store::open_in_memory().unwrap();
        s.ledger_pre(&pre("s", "main", "t1", 10)).unwrap();
        s.ledger_post(&post("s", "main", "t1", 42, 20)).unwrap();
        let row = s.ledger_row("s", "t1").unwrap().unwrap();
        assert_eq!(row.original_cmd.as_deref(), Some("git status"));
        assert_eq!(row.output_bytes, Some(42));
        assert!(row.rtk_rewritten);
    }

    #[test]
    fn post_before_pre_still_merges() {
        let s = Store::open_in_memory().unwrap();
        s.ledger_post(&post("s", "main", "t1", 42, 20)).unwrap();
        s.ledger_pre(&pre("s", "main", "t1", 10)).unwrap();
        let row = s.ledger_row("s", "t1").unwrap().unwrap();
        assert_eq!(row.original_cmd.as_deref(), Some("git status"));
        assert_eq!(row.output_bytes, Some(42));
    }

    #[test]
    fn gain_groups_by_agent_and_filters_session() {
        let s = Store::open_in_memory().unwrap();
        s.ledger_post(&post("s1", "main", "a", 100, 1)).unwrap();
        s.ledger_post(&post("s1", "main", "b", 50, 2)).unwrap();
        s.ledger_post(&post("s1", "sub1", "c", 7, 3)).unwrap();
        s.ledger_post(&post("s2", "main", "d", 1, 4)).unwrap();
        let all = s.gain(&GainQuery::default()).unwrap();
        assert_eq!(all.len(), 3);
        let s1 = s
            .gain(&GainQuery {
                session_id: Some("s1".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(s1.len(), 2);
        assert_eq!(s1[0].agent, "main");
        assert_eq!(s1[0].calls, 2);
        assert_eq!(s1[0].output_bytes, 150);
        assert_eq!(s1[0].read_calls, 0);
        assert_eq!(s1[1].output_bytes, 7);
    }

    #[test]
    fn bypass_reasons_count_uncached_bash_calls_by_note() {
        let s = Store::open_in_memory().unwrap();
        let with = |id: &str, session: &str, note: Option<&str>, status: &str| LedgerPre {
            note: note.map(Into::into),
            cache_status: status.into(),
            ..pre(session, "main", id, 1)
        };
        s.ledger_pre(&with("a", "s1", Some("not-allowed"), "bypass"))
            .unwrap();
        s.ledger_pre(&with("b", "s1", Some("not-allowed"), "bypass"))
            .unwrap();
        s.ledger_pre(&with("c", "s1", Some("writes"), "bypass"))
            .unwrap();
        s.ledger_pre(&with("d", "s1", None, "bypass")).unwrap();
        s.ledger_pre(&with("e", "s1", None, "hit")).unwrap();
        s.ledger_pre(&with("f", "s2", Some("writes"), "bypass"))
            .unwrap();
        let all = s.bypass_reasons(&GainQuery::default()).unwrap();
        assert_eq!(
            all,
            vec![
                ("not-allowed".into(), 2),
                ("writes".into(), 2),
                ("unknown".into(), 1)
            ]
        );
        let s2 = s
            .bypass_reasons(&GainQuery {
                session_id: Some("s2".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(s2, vec![("writes".into(), 1)]);
    }

    #[test]
    fn prune_respects_retention() {
        let s = Store::open_in_memory().unwrap();
        let day = 86_400_000;
        s.ledger_post(&post("s", "main", "old", 1, 0)).unwrap();
        s.ledger_post(&post("s", "main", "new", 1, 10 * day))
            .unwrap();
        assert_eq!(s.prune(5, 10 * day).unwrap(), 1);
        assert!(s.ledger_row("s", "old").unwrap().is_none());
        assert_eq!(s.prune(0, 10 * day).unwrap(), 0);
    }

    #[test]
    fn reopening_file_db_keeps_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x/rma.db");
        Store::open(&path)
            .unwrap()
            .ledger_post(&post("s", "main", "t", 3, 1))
            .unwrap();
        let s = Store::open(&path).unwrap();
        assert!(s.ledger_row("s", "t").unwrap().is_some());
    }

    fn entry(out: &str, created: i64) -> Entry {
        Entry {
            id: 0,
            repo: "/r".into(),
            epoch: 3,
            cmd: "rtk git status".into(),
            stdout: out.as_bytes().to_vec(),
            stderr: vec![],
            exit_code: 0,
            producer_session: "s".into(),
            producer_agent: "main".into(),
            producer_agent_type: None,
            created_ms: created,
            duration_ms: 12,
            private: false,
        }
    }

    #[test]
    fn cache_put_get_replace_sweep() {
        let s = Store::open_in_memory().unwrap();
        let id = s.cache_put("r", "k", &entry("one", 100)).unwrap();
        let got = s.cache_get("r", "k").unwrap().unwrap();
        assert_eq!(got.id, id);
        assert_eq!(got.stdout, b"one");
        assert_eq!(got.epoch, 3);
        assert!(s.cache_get("other-scope", "k").unwrap().is_none());
        s.cache_put("r", "k", &entry("two", 200)).unwrap();
        assert_eq!(s.cache_get("r", "k").unwrap().unwrap().stdout, b"two");
        assert_eq!(s.cache_count().unwrap(), 1);
        s.cache_put("r", "k2", &entry("x", 50)).unwrap();
        assert_eq!(s.cache_sweep(1_000, 900, 10).unwrap(), 1, "k2 too old");
        s.cache_put("r", "k3", &entry("y", 300)).unwrap();
        assert_eq!(
            s.cache_sweep(1_000, 10_000, 1).unwrap(),
            1,
            "cap keeps newest"
        );
        assert!(s.cache_get("r", "k3").unwrap().is_some());
    }

    #[test]
    fn ledger_cache_status_and_savings() {
        let s = Store::open_in_memory().unwrap();
        s.ledger_pre(&pre("s", "a", "t1", 1)).unwrap();
        s.ledger_cache("s", "t1", "pointer", 400, 30, None).unwrap();
        s.ledger_post(&post("s", "a", "t1", 60, 2)).unwrap();
        let g = s.gain(&GainQuery::default()).unwrap();
        assert_eq!(g[0].cache_hits, 1);
        assert_eq!(g[0].pointer_saved_bytes, 400);
        assert_eq!(g[0].saved_ms, 30);
        let row = s.ledger_row("s", "t1").unwrap().unwrap();
        assert_eq!(row.cache_status, "pointer");
        assert_eq!(
            row.final_cmd.as_deref(),
            Some("rtk git status"),
            "pre's command kept"
        );
    }

    #[test]
    fn global_spend_spans_sessions_over_a_rolling_day() {
        let s = Store::open_in_memory().unwrap();
        let now = 10 * rma_core::budget::GLOBAL_WINDOW_MS;
        s.ledger_post(&post("s1", "main", "t1", 400, now - 1000))
            .unwrap();
        s.ledger_post(&post("s2", "a", "t2", 800, now - 2000))
            .unwrap();
        // Older than 24 h: out of the window.
        s.ledger_post(&post(
            "s3",
            "main",
            "t3",
            4000,
            now - rma_core::budget::GLOBAL_WINDOW_MS - 1,
        ))
        .unwrap();
        let sp = s.spend("s1", "main", now).unwrap();
        assert_eq!((sp.agent, sp.session, sp.global_24h), (100, 100, 300));
    }

    #[test]
    fn gain_by_repo_groups_by_the_cwd_repository() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        for d in [&a, &b] {
            std::fs::create_dir(d.path().join(".git")).unwrap();
            std::fs::write(d.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        }
        let sub = a.path().join("src");
        std::fs::create_dir(&sub).unwrap();
        let s = Store::open_in_memory().unwrap();
        let mut p = pre("s1", "main", "t1", 1);
        p.cwd = Some(sub.display().to_string());
        s.ledger_pre(&p).unwrap();
        let mut q = post("s1", "main", "t2", 40, 2);
        q.cwd = Some(b.path().display().to_string());
        q.tool_name = "Read".into();
        s.ledger_post(&q).unwrap();
        let g = s
            .gain(&GainQuery {
                by_repo: true,
                ..Default::default()
            })
            .unwrap();
        let repos: Vec<_> = g.iter().map(|r| r.repo.clone().unwrap()).collect();
        assert_eq!(repos.len(), 2, "same session, two repos: two rows");
        assert_eq!(
            repos[0],
            a.path().canonicalize().unwrap().display().to_string(),
            "a subdirectory counts for its repo"
        );
        let mut gone = post("s1", "main", "t3", 1, 3);
        gone.cwd = Some(sub.join("deleted/dir").display().to_string());
        s.ledger_post(&gone).unwrap();
        let g = s
            .gain(&GainQuery {
                by_repo: true,
                ..Default::default()
            })
            .unwrap();
        assert!(
            g.iter().any(|r| r.repo.is_none()),
            "missing cwd: unknown repo"
        );
        let flat = s.gain(&GainQuery::default()).unwrap();
        assert_eq!(flat.len(), 1);
        assert_eq!(flat[0].repo, None);
    }

    #[test]
    fn chain_segments_merge_into_one_call() {
        let s = Store::open_in_memory().unwrap();
        s.ledger_pre(&pre("s", "a", "t1", 1)).unwrap();
        s.ledger_cache("s", "t1", "miss", 0, 0, None).unwrap();
        s.ledger_cache("s", "t1", "hit", 0, 40, None).unwrap();
        s.ledger_cache("s", "t1", "bypass", 0, 0, Some("too many dirty paths"))
            .unwrap();
        s.ledger_cache("s", "t1", "hit", 0, 10, None).unwrap();
        let row = s.ledger_row("s", "t1").unwrap().unwrap();
        assert_eq!(row.cache_status, "hit", "best status wins");
        let g = s.gain(&GainQuery::default()).unwrap();
        assert_eq!((g[0].cache_segments, g[0].served_segments), (4, 2));
        assert_eq!(g[0].cache_hits, 1, "still one call");
        assert_eq!(g[0].saved_ms, 50);
    }

    #[test]
    fn spend_per_agent_and_session() {
        let s = Store::open_in_memory().unwrap();
        s.ledger_post(&post("s", "a", "t1", 400, 1)).unwrap();
        s.ledger_post(&post("s", "b", "t2", 800, 2)).unwrap();
        s.ledger_post(&post("other", "a", "t3", 4000, 3)).unwrap();
        let sp = s.spend("s", "a", rma_core::protocol::now_ms()).unwrap();
        assert_eq!((sp.agent, sp.session), (100, 300));
        let sp = s
            .spend("s", "nobody", rma_core::protocol::now_ms())
            .unwrap();
        assert_eq!((sp.agent, sp.session), (0, 300));
    }

    #[test]
    fn reconcile_with_rtk_history() {
        let d = tempfile::tempdir().unwrap();
        let rtk = d.path().join("history.db");
        let c = rusqlite::Connection::open(&rtk).unwrap();
        c.execute_batch(
            "CREATE TABLE commands (id INTEGER PRIMARY KEY, timestamp TEXT NOT NULL,
               original_cmd TEXT NOT NULL, rtk_cmd TEXT NOT NULL, input_tokens INTEGER NOT NULL,
               output_tokens INTEGER NOT NULL, saved_tokens INTEGER NOT NULL,
               savings_pct REAL NOT NULL, exec_time_ms INTEGER DEFAULT 0,
               project_path TEXT DEFAULT '', invocation_id TEXT);",
        )
        .unwrap();
        let t0 = crate::rtk_history::parse_ts_ms("2026-12-11T10:00:00Z").unwrap();
        let ts = |ms: i64| {
            format!(
                "{}.{:03}000000+00:00",
                crate::rtk_history::format_utc(ms),
                ms % 1000
            )
        };
        c.execute(
            "INSERT INTO commands (timestamp, original_cmd, rtk_cmd, input_tokens, output_tokens,
                 saved_tokens, savings_pct, project_path) VALUES (?1, 'git status', 'rtk git status',
                 300, 60, 240, 80.0, '/p')",
            [ts(t0 + 500)],
        )
        .unwrap();
        drop(c);

        let s = Store::open_in_memory().unwrap();
        let mut p = pre("s", "a", "t1", t0);
        p.cwd = Some("/p".into());
        p.original_cmd = Some("git status".into());
        s.ledger_pre(&p).unwrap();
        s.ledger_post(&post("s", "a", "t1", 240, t0 + 900)).unwrap();
        // Too recent: not settled yet.
        assert_eq!(s.reconcile_rtk(&rtk, t0 + 1_000).unwrap(), 0);
        assert_eq!(s.reconcile_rtk(&rtk, t0 + 60_000).unwrap(), 1);
        let g = s.gain(&GainQuery::default()).unwrap();
        assert_eq!(g[0].rtk_matched_calls, 1);
        assert_eq!(g[0].rtk_input_tokens, 300);
        assert_eq!(g[0].rtk_saved_tokens, 240);
        // Settled rows are not reconsidered.
        assert_eq!(s.reconcile_rtk(&rtk, t0 + 120_000).unwrap(), 0);
        // Missing RTK db: settles as "none".
        s.ledger_pre(&{
            let mut p = pre("s", "a", "t2", t0 + 200_000);
            p.cwd = Some("/p".into());
            p
        })
        .unwrap();
        s.ledger_post(&post("s", "a", "t2", 10, t0 + 200_100))
            .unwrap();
        assert_eq!(
            s.reconcile_rtk(&d.path().join("nope.db"), t0 + 300_000)
                .unwrap(),
            1
        );
    }

    #[test]
    fn board_post_and_query() {
        use rma_core::protocol::{BoardPost, BoardQuery};
        let s = Store::open_in_memory().unwrap();
        let post = |topic: &str, text: &str, ts| {
            s.board_post(
                &BoardPost {
                    repo: "/r".into(),
                    author: "a".into(),
                    topic: topic.into(),
                    text: text.into(),
                    ..Default::default()
                },
                ts,
            )
            .unwrap()
        };
        post("bug", "parser fails on empty input (src/parser.rs:42)", 1);
        post("perf", "slow test: tests/big.rs", 2);
        post("bug", "100%_done marker", 3);
        let q = |topic: Option<&str>, contains: Option<&str>| {
            s.board_query(&BoardQuery {
                repo: "/r".into(),
                topic: topic.map(String::from),
                contains: contains.map(String::from),
                limit: 0,
            })
            .unwrap()
        };
        assert_eq!(q(None, None).len(), 3);
        assert_eq!(q(None, None)[0].ts_ms, 3, "newest first");
        assert_eq!(q(Some("bug"), None).len(), 2);
        assert_eq!(q(None, Some("PARSER")).len(), 1, "case-insensitive");
        assert_eq!(q(None, Some("%_")).len(), 1, "LIKE wildcards escaped");
        assert!(s
            .board_query(&BoardQuery {
                repo: "/other".into(),
                ..Default::default()
            })
            .unwrap()
            .is_empty());
    }

    fn beat(pid: u32, account: &str) -> rma_core::protocol::PeerBeat {
        rma_core::protocol::PeerBeat {
            pid,
            session_id: Some(format!("sess-{pid}")),
            account: account.into(),
            cwd: Some("/p".into()),
            push: false,
        }
    }

    fn msg(from: Option<u32>, to: &str) -> rma_core::protocol::MsgSend {
        rma_core::protocol::MsgSend {
            from_pid: from,
            to: to.into(),
            text: "hi".into(),
        }
    }

    #[test]
    fn peers_route_messages_across_accounts() {
        let s = Store::open_in_memory().unwrap();
        s.peer_beat(&beat(10, "work"), 1_000).unwrap();
        s.peer_beat(&beat(20, "perso"), 1_000).unwrap();
        s.peer_beat(&beat(21, "perso"), 1_000).unwrap();
        let ids: Vec<_> = s
            .peer_list(2_000)
            .unwrap()
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(ids, ["work:10", "perso:20", "perso:21"]);

        // By account: both sessions of it; never back to the sender.
        assert_eq!(
            s.msg_send(&msg(Some(10), "perso"), 2_000).unwrap(),
            ["perso:20", "perso:21"]
        );
        assert_eq!(
            s.msg_send(&msg(Some(20), "*"), 2_000).unwrap(),
            ["work:10", "perso:21"]
        );
        assert_eq!(
            s.msg_send(&msg(None, "perso:21"), 2_000).unwrap(),
            ["perso:21"]
        );
        assert_eq!(
            s.msg_send(&msg(None, "sess-1"), 2_000).unwrap(),
            ["work:10"]
        );
        assert!(s.msg_send(&msg(None, "nobody"), 2_000).unwrap().is_empty());

        let got = s.msg_fetch(21, 3_000).unwrap();
        let from: Vec<_> = got.iter().map(|m| m.from.as_str()).collect();
        assert_eq!(from, ["work:10", "perso:20", "you"]);
        assert!(s.msg_fetch(21, 3_000).unwrap().is_empty(), "delivered once");
    }

    #[test]
    fn dead_peers_vanish_and_a_reused_pid_gets_nothing_old() {
        let s = Store::open_in_memory().unwrap();
        s.peer_beat(&beat(10, "work"), 1_000).unwrap();
        s.peer_beat(&beat(20, "perso"), 1_000).unwrap();
        s.msg_send(&msg(Some(10), "perso"), 1_000).unwrap();
        // perso:20 stops beating; work:10 keeps going.
        s.peer_beat(&beat(10, "work"), 1_000 + PEER_TTL_MS).unwrap();
        let ids: Vec<_> = s
            .peer_list(2_000 + PEER_TTL_MS)
            .unwrap()
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(ids, ["work:10"]);
        // A new process with the same pid must not receive the old one's mail.
        s.peer_beat(&beat(20, "perso"), 3_000 + PEER_TTL_MS)
            .unwrap();
        assert!(s.msg_fetch(20, 3_000 + PEER_TTL_MS).unwrap().is_empty());
        s.peer_bye(10).unwrap();
        assert_eq!(s.peer_list(3_000 + PEER_TTL_MS).unwrap().len(), 1);
    }
}
