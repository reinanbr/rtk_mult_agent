//! In-memory cache coordination: repo epochs, writers in flight, in-flight runs and
//! their waiters, and what each agent has already received.
//!
//! Correctness rules (docs/ARCHITECTURE.md §4):
//! - While any writer is in flight in a repo (Bash writer or Edit/Write between Pre and
//!   PostToolUse), nothing is served from or stored into that repo's cache.
//! - A Bash writer bumps the repo epoch when it starts and when it ends; entries from an
//!   older epoch are never served.
//! - A run is stored only if: no epoch change and no writer during the run, and the key
//!   recomputed after the run equals the key before it.
//! - Same-agent pointer only if that agent received this exact entry, in the same
//!   compaction generation, and wasn't already given a pointer for it (next run = full).

use crate::store::{Entry, Store};
use anyhow::Result;
use rma_core::protocol::{
    b64, CacheBegin, CacheEnd, CacheReply, CachedOutput, ReadEvent, ReadReply, WriterEvent,
};
use std::collections::HashMap;
use tokio::sync::oneshot;

#[derive(Debug, Clone)]
pub struct Limits {
    pub writer_timeout_ms: i64,
    pub background_volatile_ms: i64,
    pub max_output_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            writer_timeout_ms: 600_000,
            background_volatile_ms: 600_000,
            max_output_bytes: 1_000_000,
        }
    }
}

#[derive(Debug, Default)]
struct RepoState {
    epoch: u64,
    /// tool_use_id → start time.
    writers: HashMap<String, i64>,
    volatile_until_ms: i64,
}

impl RepoState {
    fn prune(&mut self, now: i64, timeout: i64) {
        self.writers.retain(|_, start| now - *start < timeout);
    }

    fn busy(&self, now: i64) -> Option<&'static str> {
        if !self.writers.is_empty() {
            Some("a write is in progress in this repo")
        } else if self.volatile_until_ms > now {
            Some("a background command may be writing in this repo")
        } else {
            None
        }
    }
}

fn output_digest(e: &Entry) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&(e.stdout.len() as u64).to_le_bytes());
    h.update(&e.stdout);
    h.update(&e.stderr);
    h.update(&e.exit_code.to_le_bytes());
    *h.finalize().as_bytes()
}

/// Outputs at or below this size are re-sent instead of replaced by a pointer.
pub const POINTER_MIN_BYTES: usize = 300;

type Waiter = oneshot::Sender<Option<Entry>>;

struct InFlight {
    conn: u64,
    epoch: u64,
    begin: CacheBegin,
    waiters: Vec<Waiter>,
}

#[derive(Debug, Clone)]
struct Seen {
    entry_id: i64,
    /// Hash of the output the agent received. An entry re-stored under the same key keeps
    /// its id but may hold different output (a write outside the key changed it): the
    /// "unchanged" pointer is only true if this matches.
    output: [u8; 32],
    gen: u64,
    pointer_given: bool,
}

#[derive(Debug, Clone)]
struct ReadSeen {
    sig: String,
    gen: u64,
    pointer_given: bool,
    at_ms: i64,
}

/// What `begin` decided.
pub enum Begin {
    Reply(CacheReply),
    /// Wait for the identical run in flight, then call [`CacheState::after_wait`].
    Wait(oneshot::Receiver<Option<Entry>>),
}

#[derive(Default)]
pub struct CacheState {
    pub limits: Limits,
    repos: HashMap<String, RepoState>,
    inflight: HashMap<(String, String), InFlight>,
    /// (session, agent, scope + key) → what that agent received.
    seen: HashMap<(String, String, String), Seen>,
    /// (session, agent, path, range) → last delivered Read.
    reads: HashMap<(String, String, String, String), ReadSeen>,
    /// session → compaction generation.
    gens: HashMap<String, u64>,
}

fn output(e: &Entry, now: i64) -> CachedOutput {
    CachedOutput {
        entry_id: e.id,
        stdout_b64: b64(&e.stdout),
        stderr_b64: b64(&e.stderr),
        exit_code: e.exit_code,
        producer_session: e.producer_session.clone(),
        producer_agent: e.producer_agent.clone(),
        producer_agent_type: e.producer_agent_type.clone(),
        age_ms: now - e.created_ms,
        duration_ms: e.duration_ms,
    }
}

impl CacheState {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            ..Default::default()
        }
    }

    fn gen(&self, session: &str) -> u64 {
        self.gens.get(session).copied().unwrap_or(0)
    }

    fn repo(&mut self, repo: &str, now: i64) -> &mut RepoState {
        let timeout = self.limits.writer_timeout_ms;
        let st = self.repos.entry(repo.to_string()).or_default();
        st.prune(now, timeout);
        st
    }

    fn seen_key(b: &CacheBegin) -> (String, String, String) {
        (
            b.session_id.clone(),
            b.agent.clone(),
            format!("{}\0{}", b.scope_id, b.key),
        )
    }

    fn hit(&mut self, b: &CacheBegin, e: &Entry, now: i64, waited: bool) -> CacheReply {
        let gen = self.gen(&b.session_id);
        let sk = Self::seen_key(b);
        // Never-worse: a pointer must be clearly smaller than what it replaces.
        let pointer = !waited
            && b.repeat_pointer
            && e.stdout.len() + e.stderr.len() > POINTER_MIN_BYTES
            && self.seen.get(&sk).is_some_and(|s| {
                s.entry_id == e.id
                    && s.output == output_digest(e)
                    && s.gen == gen
                    && !s.pointer_given
            });
        self.seen.insert(
            sk,
            Seen {
                entry_id: e.id,
                output: output_digest(e),
                gen,
                pointer_given: pointer,
            },
        );
        CacheReply::Hit {
            entry: output(e, now),
            pointer,
            waited,
            same_agent: e.producer_session == b.session_id && e.producer_agent == b.agent,
        }
    }

    pub fn begin(&mut self, store: &Store, b: &CacheBegin, conn: u64, now: i64) -> Result<Begin> {
        if let Some(why) = self.repo(&b.repo, now).busy(now) {
            return Ok(Begin::Reply(CacheReply::Bypass { reason: why.into() }));
        }
        if let Some(e) = store.cache_get(&b.scope_id, &b.key)? {
            // The epoch of the repo that produced the entry: the same repo in path mode;
            // in content mode another worktree, whose writes must still invalidate it.
            let producer = self.repo(&e.repo, now);
            let fresh = e.epoch == producer.epoch
                && producer.busy(now).is_none()
                && now - e.created_ms <= b.ttl_ms as i64;
            let producer = e.producer_session == b.session_id && e.producer_agent == b.agent;
            if fresh && (!e.private || producer) {
                return Ok(Begin::Reply(self.hit(b, &e, now, false)));
            }
            if !fresh {
                store.cache_delete(e.id)?;
            }
            // Private and not ours: run it ourselves (our result replaces the entry).
        }
        let ik = (b.scope_id.clone(), b.key.clone());
        if let Some(f) = self.inflight.get_mut(&ik) {
            let (tx, rx) = oneshot::channel();
            f.waiters.push(tx);
            return Ok(Begin::Wait(rx));
        }
        let epoch = self.repo(&b.repo, now).epoch;
        self.inflight.insert(
            ik,
            InFlight {
                conn,
                epoch,
                begin: b.clone(),
                waiters: vec![],
            },
        );
        Ok(Begin::Reply(CacheReply::Lead))
    }

    /// Result for a waiter once the leader finished (or gave up).
    pub fn after_wait(&mut self, b: &CacheBegin, got: Option<Entry>, now: i64) -> CacheReply {
        match got {
            Some(e) => self.hit(b, &e, now, true),
            None => CacheReply::Bypass {
                reason: "the identical run in progress could not be reused".into(),
            },
        }
    }

    /// The leader finished. Returns whether the result was stored.
    pub fn end(
        &mut self,
        store: &Store,
        scope: &str,
        key: &str,
        conn: u64,
        end: &CacheEnd,
        now: i64,
    ) -> Result<bool> {
        let ik = (scope.to_string(), key.to_string());
        let Some(f) = self.inflight.remove(&ik) else {
            tracing::debug!(key, conn, "cache: end without a lead in flight");
            return Ok(false);
        };
        if f.conn != conn {
            tracing::debug!(
                key,
                conn,
                lead = f.conn,
                "cache: end from another connection"
            );
            // Not ours (shouldn't happen): put it back untouched.
            self.inflight.insert(ik, f);
            return Ok(false);
        }
        let stdout = rma_core::protocol::unb64(&end.stdout_b64);
        let stderr = rma_core::protocol::unb64(&end.stderr_b64);
        let max_output = self.limits.max_output_bytes;
        let repo = self.repo(&f.begin.repo, now);
        let ok = end.storable
            && end.key_after.as_deref() == Some(key)
            && repo.epoch == f.epoch
            && repo.busy(now).is_none()
            && stdout.len() + stderr.len() <= max_output;
        if !ok {
            tracing::debug!(
                cmd = %f.begin.cmd,
                storable = end.storable,
                key_changed = end.key_after.as_deref() != Some(key),
                epoch_changed = repo.epoch != f.epoch,
                busy = ?repo.busy(now),
                "cache: not stored"
            );
        }
        let mut stored = None;
        if ok {
            let private = rma_core::redact::contains_secret(&String::from_utf8_lossy(&stdout))
                || rma_core::redact::contains_secret(&String::from_utf8_lossy(&stderr));
            let mut e = Entry {
                id: 0,
                repo: f.begin.repo.clone(),
                epoch: f.epoch,
                cmd: f.begin.cmd.clone(),
                stdout,
                stderr,
                exit_code: end.exit_code,
                producer_session: f.begin.session_id.clone(),
                producer_agent: f.begin.agent.clone(),
                producer_agent_type: f.begin.agent_type.clone(),
                created_ms: now,
                duration_ms: end.duration_ms,
                private,
            };
            e.id = store.cache_put(scope, key, &e)?;
            // The leader has now received this entry.
            let gen = self.gen(&f.begin.session_id);
            self.seen.insert(
                Self::seen_key(&f.begin),
                Seen {
                    entry_id: e.id,
                    output: output_digest(&e),
                    gen,
                    pointer_given: false,
                },
            );
            stored = Some(e);
        }
        for w in f.waiters {
            // Waiters are other calls: never hand them an entry that holds secrets.
            let _ = w.send(stored.clone().filter(|e| !e.private));
        }
        Ok(stored.is_some())
    }

    /// The leader's connection closed without `CacheEnd`: release its waiters.
    pub fn abandon(&mut self, scope: &str, key: &str, conn: u64) {
        let ik = (scope.to_string(), key.to_string());
        if self.inflight.get(&ik).is_some_and(|f| f.conn == conn) {
            if let Some(f) = self.inflight.remove(&ik) {
                for w in f.waiters {
                    let _ = w.send(None);
                }
            }
        }
    }

    pub fn writer_begin(&mut self, w: &WriterEvent, now: i64) {
        let bg = self.limits.background_volatile_ms;
        let st = self.repo(&w.repo, now);
        st.writers.insert(w.tool_use_id.clone(), now);
        if w.kind == "bash" {
            st.epoch += 1;
        }
        if w.background {
            st.volatile_until_ms = st.volatile_until_ms.max(now + bg);
        }
    }

    pub fn writer_end(&mut self, w: &WriterEvent, now: i64) {
        let st = self.repo(&w.repo, now);
        st.writers.remove(&w.tool_use_id);
        if w.kind == "bash" {
            st.epoch += 1;
        }
    }

    pub fn compacted(&mut self, session: &str) {
        *self.gens.entry(session.to_string()).or_default() += 1;
    }

    fn read_key(r: &ReadEvent) -> (String, String, String, String) {
        (
            r.session_id.clone(),
            r.agent.clone(),
            r.path.clone(),
            r.range.clone(),
        )
    }

    pub fn read_check(&mut self, r: &ReadEvent) -> ReadReply {
        let gen = self.gen(&r.session_id);
        let k = Self::read_key(r);
        match self.reads.get_mut(&k) {
            Some(s) if s.sig == r.sig && s.gen == gen && !s.pointer_given => {
                s.pointer_given = true;
                ReadReply {
                    dedup: true,
                    since_ms: s.at_ms,
                }
            }
            _ => ReadReply::default(),
        }
    }

    pub fn read_delivered(&mut self, r: &ReadEvent, now: i64) {
        let gen = self.gen(&r.session_id);
        self.reads.insert(
            Self::read_key(r),
            ReadSeen {
                sig: r.sig.clone(),
                gen,
                pointer_given: false,
                at_ms: now,
            },
        );
    }

    pub fn repo_epoch(&self, repo: &str) -> u64 {
        self.repos.get(repo).map_or(0, |r| r.epoch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn begin(agent: &str, key: &str) -> CacheBegin {
        CacheBegin {
            scope_id: "r".into(),
            key: key.into(),
            repo: "/repo".into(),
            session_id: "s".into(),
            agent: agent.into(),
            tool_use_id: format!("t-{agent}"),
            cmd: "rtk git status".into(),
            ttl_ms: 300_000,
            repeat_pointer: true,
            ..Default::default()
        }
    }

    fn end_ok(key: &str, out: &str) -> CacheEnd {
        // Pad so outputs are above the pointer threshold.
        let out = format!("{out}{}", " ".repeat(POINTER_MIN_BYTES));
        CacheEnd {
            key_after: Some(key.into()),
            stdout_b64: b64(out.as_bytes()),
            stderr_b64: String::new(),
            exit_code: 0,
            duration_ms: 40,
            storable: true,
        }
    }

    fn reply(b: Begin) -> CacheReply {
        match b {
            Begin::Reply(r) => r,
            Begin::Wait(_) => panic!("unexpected wait"),
        }
    }

    fn writer(id: &str, kind: &str) -> WriterEvent {
        WriterEvent {
            repo: "/repo".into(),
            session_id: "s".into(),
            agent: "w".into(),
            tool_use_id: id.into(),
            kind: kind.into(),
            background: false,
        }
    }

    fn setup() -> (CacheState, Store) {
        (CacheState::default(), Store::open_in_memory().unwrap())
    }

    #[test]
    fn miss_lead_store_then_cross_agent_hit_then_same_agent_pointer_once() {
        let (mut c, s) = setup();
        assert_eq!(
            reply(c.begin(&s, &begin("a", "k"), 1, 0).unwrap()),
            CacheReply::Lead
        );
        assert!(c.end(&s, "r", "k", 1, &end_ok("k", "clean"), 10).unwrap());

        // Agent b: full output with hit (not same agent).
        match reply(c.begin(&s, &begin("b", "k"), 2, 20).unwrap()) {
            CacheReply::Hit {
                pointer,
                same_agent,
                entry,
                ..
            } => {
                assert!(!pointer && !same_agent);
                assert_eq!(entry.producer_agent, "a");
            }
            r => panic!("{r:?}"),
        }
        // Agent a again: pointer (it received the output when it ran it).
        assert!(matches!(
            reply(c.begin(&s, &begin("a", "k"), 3, 30).unwrap()),
            CacheReply::Hit {
                pointer: true,
                same_agent: true,
                ..
            }
        ));
        // And again: full output (escape hatch), then pointer again.
        assert!(matches!(
            reply(c.begin(&s, &begin("a", "k"), 4, 40).unwrap()),
            CacheReply::Hit { pointer: false, .. }
        ));
        assert!(matches!(
            reply(c.begin(&s, &begin("a", "k"), 5, 50).unwrap()),
            CacheReply::Hit { pointer: true, .. }
        ));
    }

    #[test]
    fn pointer_only_if_the_output_itself_is_unchanged() {
        let (mut c, s) = setup();
        reply(c.begin(&s, &begin("a", "k"), 1, 0).unwrap());
        c.end(&s, "r", "k", 1, &end_ok("k", "before"), 1).unwrap();
        // A writer whose effect the key can't see (e.g. ignored files) runs; afterwards
        // the same key is re-run by agent b and stored again, with different output.
        c.writer_begin(&writer("w1", "bash"), 2);
        c.writer_end(&writer("w1", "bash"), 3);
        reply(c.begin(&s, &begin("b", "k"), 2, 4).unwrap());
        c.end(&s, "r", "k", 2, &end_ok("k", "after"), 5).unwrap();
        // Agent a received "before": it must get the new output, not "unchanged".
        match reply(c.begin(&s, &begin("a", "k"), 3, 6).unwrap()) {
            CacheReply::Hit { pointer, entry, .. } => {
                assert!(!pointer);
                assert!(
                    String::from_utf8_lossy(&rma_core::protocol::unb64(&entry.stdout_b64))
                        .starts_with("after")
                );
            }
            r => panic!("{r:?}"),
        }
    }

    #[test]
    fn tiny_outputs_are_resent_not_pointed() {
        let (mut c, s) = setup();
        reply(c.begin(&s, &begin("a", "k"), 1, 0).unwrap());
        let mut e = end_ok("k", "");
        e.stdout_b64 = b64(b"clean");
        c.end(&s, "r", "k", 1, &e, 1).unwrap();
        assert!(matches!(
            reply(c.begin(&s, &begin("a", "k"), 2, 2).unwrap()),
            CacheReply::Hit { pointer: false, .. }
        ));
    }

    #[test]
    fn compaction_resets_pointers() {
        let (mut c, s) = setup();
        reply(c.begin(&s, &begin("a", "k"), 1, 0).unwrap());
        c.end(&s, "r", "k", 1, &end_ok("k", "x"), 1).unwrap();
        c.compacted("s");
        assert!(matches!(
            reply(c.begin(&s, &begin("a", "k"), 2, 2).unwrap()),
            CacheReply::Hit { pointer: false, .. }
        ));
    }

    #[test]
    fn pointer_disabled_by_config() {
        let (mut c, s) = setup();
        let mut b = begin("a", "k");
        b.repeat_pointer = false;
        reply(c.begin(&s, &b, 1, 0).unwrap());
        c.end(&s, "r", "k", 1, &end_ok("k", "x"), 1).unwrap();
        assert!(matches!(
            reply(c.begin(&s, &b, 2, 2).unwrap()),
            CacheReply::Hit { pointer: false, .. }
        ));
    }

    #[test]
    fn key_changed_during_run_is_not_stored() {
        let (mut c, s) = setup();
        reply(c.begin(&s, &begin("a", "k"), 1, 0).unwrap());
        let mut e = end_ok("k", "x");
        e.key_after = Some("k-other".into());
        assert!(!c.end(&s, "r", "k", 1, &e, 1).unwrap());
        assert_eq!(s.cache_count().unwrap(), 0);
    }

    #[test]
    fn writer_in_flight_blocks_serving_and_storing() {
        let (mut c, s) = setup();
        // Entry exists.
        reply(c.begin(&s, &begin("a", "k"), 1, 0).unwrap());
        c.end(&s, "r", "k", 1, &end_ok("k", "x"), 1).unwrap();
        // An Edit starts in the repo: no hits.
        c.writer_begin(&writer("e1", "edit"), 2);
        assert!(matches!(
            reply(c.begin(&s, &begin("b", "k"), 2, 3).unwrap()),
            CacheReply::Bypass { .. }
        ));
        c.writer_end(&writer("e1", "edit"), 4);
        // Edit doesn't bump the epoch: the content key already reflects its change.
        assert!(matches!(
            reply(c.begin(&s, &begin("b", "k"), 3, 5).unwrap()),
            CacheReply::Hit { .. }
        ));
    }

    #[test]
    fn bash_writer_bumps_epoch_and_invalidates() {
        let (mut c, s) = setup();
        reply(c.begin(&s, &begin("a", "k"), 1, 0).unwrap());
        c.end(&s, "r", "k", 1, &end_ok("k", "x"), 1).unwrap();
        c.writer_begin(&writer("b1", "bash"), 2);
        c.writer_end(&writer("b1", "bash"), 3);
        assert_eq!(c.repo_epoch("/repo"), 2);
        assert_eq!(
            reply(c.begin(&s, &begin("b", "k"), 2, 4).unwrap()),
            CacheReply::Lead
        );
    }

    #[test]
    fn writer_during_lead_prevents_store() {
        let (mut c, s) = setup();
        reply(c.begin(&s, &begin("a", "k"), 1, 0).unwrap());
        c.writer_begin(&writer("b1", "bash"), 1);
        c.writer_end(&writer("b1", "bash"), 2);
        assert!(!c.end(&s, "r", "k", 1, &end_ok("k", "x"), 3).unwrap());
    }

    #[test]
    fn stale_writer_times_out() {
        let (mut c, s) = setup();
        c.limits.writer_timeout_ms = 100;
        c.writer_begin(&writer("lost", "edit"), 0);
        assert!(matches!(
            reply(c.begin(&s, &begin("a", "k"), 1, 50).unwrap()),
            CacheReply::Bypass { .. }
        ));
        assert_eq!(
            reply(c.begin(&s, &begin("a", "k"), 1, 150).unwrap()),
            CacheReply::Lead
        );
    }

    #[test]
    fn background_writer_makes_repo_volatile() {
        let (mut c, s) = setup();
        c.limits.background_volatile_ms = 1_000;
        let mut w = writer("bg", "bash");
        w.background = true;
        c.writer_begin(&w, 0);
        c.writer_end(&w, 1);
        assert!(matches!(
            reply(c.begin(&s, &begin("a", "k"), 1, 500).unwrap()),
            CacheReply::Bypass { .. }
        ));
        assert_eq!(
            reply(c.begin(&s, &begin("a", "k"), 1, 1_001).unwrap()),
            CacheReply::Lead
        );
    }

    #[test]
    fn ttl_expiry() {
        let (mut c, s) = setup();
        reply(c.begin(&s, &begin("a", "k"), 1, 0).unwrap());
        c.end(&s, "r", "k", 1, &end_ok("k", "x"), 0).unwrap();
        let mut b = begin("b", "k");
        b.ttl_ms = 100;
        assert_eq!(reply(c.begin(&s, &b, 2, 101).unwrap()), CacheReply::Lead);
    }

    #[test]
    fn in_flight_dedup_waiters_get_leader_result() {
        let (mut c, s) = setup();
        assert_eq!(
            reply(c.begin(&s, &begin("a", "k"), 1, 0).unwrap()),
            CacheReply::Lead
        );
        let Begin::Wait(mut rx) = c.begin(&s, &begin("b", "k"), 2, 1).unwrap() else {
            panic!("expected wait")
        };
        assert!(rx.try_recv().is_err(), "still waiting");
        c.end(&s, "r", "k", 1, &end_ok("k", "shared"), 5).unwrap();
        let got = rx.try_recv().unwrap();
        match c.after_wait(&begin("b", "k"), got, 6) {
            CacheReply::Hit {
                waited: true,
                entry,
                ..
            } => {
                assert!(rma_core::protocol::unb64(&entry.stdout_b64).starts_with(b"shared"));
            }
            r => panic!("{r:?}"),
        }
    }

    #[test]
    fn abandoned_leader_releases_waiters() {
        let (mut c, s) = setup();
        reply(c.begin(&s, &begin("a", "k"), 1, 0).unwrap());
        let Begin::Wait(mut rx) = c.begin(&s, &begin("b", "k"), 2, 1).unwrap() else {
            panic!()
        };
        c.abandon("r", "k", 1);
        assert_eq!(rx.try_recv().unwrap(), None);
        assert!(matches!(
            c.after_wait(&begin("b", "k"), None, 2),
            CacheReply::Bypass { .. }
        ));
        // Next request leads again.
        assert_eq!(
            reply(c.begin(&s, &begin("b", "k"), 3, 3).unwrap()),
            CacheReply::Lead
        );
    }

    #[test]
    fn unstorable_result_releases_waiters_without_output() {
        let (mut c, s) = setup();
        reply(c.begin(&s, &begin("a", "k"), 1, 0).unwrap());
        let Begin::Wait(mut rx) = c.begin(&s, &begin("b", "k"), 2, 1).unwrap() else {
            panic!()
        };
        let mut e = end_ok("k", "x");
        e.storable = false;
        c.end(&s, "r", "k", 1, &e, 2).unwrap();
        assert_eq!(rx.try_recv().unwrap(), None);
    }

    #[test]
    fn scopes_do_not_share() {
        let (mut c, s) = setup();
        let mut a = begin("a", "k");
        a.scope_id = "a:s:a".into();
        reply(c.begin(&s, &a, 1, 0).unwrap());
        c.end(&s, "a:s:a", "k", 1, &end_ok("k", "x"), 1).unwrap();
        let mut b = begin("b", "k");
        b.scope_id = "a:s:b".into();
        assert_eq!(reply(c.begin(&s, &b, 2, 2).unwrap()), CacheReply::Lead);
    }

    #[test]
    fn read_dedup_once_per_unchanged_range() {
        let mut c = CacheState::default();
        let r = ReadEvent {
            session_id: "s".into(),
            agent: "a".into(),
            path: "/repo/a.rs".into(),
            range: String::new(),
            sig: "sig1".into(),
        };
        assert!(!c.read_check(&r).dedup, "never delivered");
        c.read_delivered(&r, 10);
        assert!(c.read_check(&r).dedup);
        assert!(!c.read_check(&r).dedup, "second attempt gets the content");
        c.read_delivered(&r, 20);
        let mut changed = r.clone();
        changed.sig = "sig2".into();
        assert!(!c.read_check(&changed).dedup, "file changed");
        let mut other = r.clone();
        other.agent = "b".into();
        assert!(!c.read_check(&other).dedup, "other agent never received it");
        c.compacted("s");
        assert!(!c.read_check(&r).dedup, "compaction resets");
    }

    #[test]
    fn output_with_secrets_is_served_only_to_its_producer() {
        let (mut c, s) = setup();
        reply(c.begin(&s, &begin("a", "k"), 1, 0).unwrap());
        let Begin::Wait(mut rx) = c.begin(&s, &begin("b", "k"), 2, 1).unwrap() else {
            panic!()
        };
        c.end(&s, "r", "k", 1, &end_ok("k", "AWS=AKIAIOSFODNN7EXAMPLE"), 2)
            .unwrap();
        assert_eq!(rx.try_recv().unwrap(), None, "waiter runs it itself");
        assert!(s.cache_get("r", "k").unwrap().unwrap().private);
        assert_eq!(
            reply(c.begin(&s, &begin("b", "k"), 3, 3).unwrap()),
            CacheReply::Lead
        );
        c.abandon("r", "k", 3);
        assert!(matches!(
            reply(c.begin(&s, &begin("a", "k"), 4, 4).unwrap()),
            CacheReply::Hit {
                same_agent: true,
                ..
            }
        ));
    }
}
