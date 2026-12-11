//! SQLite store. One connection, owned by the daemon behind a mutex; all access goes
//! through `spawn_blocking`. WAL mode so `rtk_mult_agent gain` can read while the daemon
//! writes.

use anyhow::{Context, Result};
use rma_core::protocol::{AgentGain, GainQuery, LedgerPost, LedgerPre};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

const SCHEMA_VERSION: i64 = 1;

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
        Ok(())
    }

    /// Record what the agent asked for (PreToolUse). If PostToolUse arrived first (daemon
    /// restarted in between), fill in the pre-call fields of the existing row.
    pub fn ledger_pre(&self, e: &LedgerPre) -> Result<()> {
        self.conn.execute(
            "INSERT INTO ledger (ts_ms, session_id, agent, agent_type, tool_use_id, tool_name, cwd,
                                 original_cmd, final_cmd, rtk_rewritten, cache_status, pre_ts_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?1)
             ON CONFLICT (session_id, tool_use_id) DO UPDATE SET
                 cwd = excluded.cwd,
                 original_cmd = excluded.original_cmd,
                 final_cmd = COALESCE(ledger.final_cmd, excluded.final_cmd),
                 rtk_rewritten = excluded.rtk_rewritten,
                 cache_status = excluded.cache_status,
                 pre_ts_ms = excluded.pre_ts_ms",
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
            ],
        )?;
        Ok(())
    }

    /// Record what the agent received (PostToolUse / PostToolUseFailure).
    pub fn ledger_post(&self, e: &LedgerPost) -> Result<()> {
        self.conn.execute(
            "INSERT INTO ledger (ts_ms, session_id, agent, agent_type, tool_use_id, tool_name,
                                 final_cmd, post_ts_ms, output_bytes, duration_ms, failed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?1, ?8, ?9, ?10)
             ON CONFLICT (session_id, tool_use_id) DO UPDATE SET
                 final_cmd = COALESCE(excluded.final_cmd, ledger.final_cmd),
                 post_ts_ms = excluded.post_ts_ms,
                 output_bytes = excluded.output_bytes,
                 duration_ms = excluded.duration_ms,
                 failed = excluded.failed",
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
            ],
        )?;
        Ok(())
    }

    pub fn gain(&self, q: &GainQuery) -> Result<Vec<AgentGain>> {
        let mut stmt = self.conn.prepare(
            "SELECT session_id, agent, MAX(agent_type), COUNT(*), SUM(rtk_rewritten),
                    SUM(COALESCE(output_bytes, 0)), SUM(raw_bytes),
                    SUM(cache_status = 'hit'), MIN(ts_ms), MAX(ts_ms)
             FROM ledger
             WHERE (?1 IS NULL OR session_id = ?1) AND (?2 IS NULL OR ts_ms >= ?2)
             GROUP BY session_id, agent
             ORDER BY MIN(ts_ms)",
        )?;
        let rows = stmt.query_map(params![q.session_id, q.since_ms], |r| {
            Ok(AgentGain {
                session_id: r.get(0)?,
                agent: r.get(1)?,
                agent_type: r.get(2)?,
                calls: r.get::<_, i64>(3)? as u64,
                rtk_rewritten_calls: r.get::<_, i64>(4)? as u64,
                output_bytes: r.get::<_, i64>(5)? as u64,
                raw_bytes: r.get::<_, Option<i64>>(6)?.map(|b| b as u64),
                cache_hits: r.get::<_, i64>(7)? as u64,
                first_ts_ms: r.get(8)?,
                last_ts_ms: r.get(9)?,
            })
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
                since_ms: None,
            })
            .unwrap();
        assert_eq!(s1.len(), 2);
        assert_eq!(s1[0].agent, "main");
        assert_eq!(s1[0].calls, 2);
        assert_eq!(s1[0].output_bytes, 150);
        assert_eq!(s1[0].raw_bytes, None);
        assert_eq!(s1[1].output_bytes, 7);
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
}
