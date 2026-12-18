//! Daemon wire protocol: one JSON object per line, request then response, over a Unix
//! socket. Versioned so an old hook talking to a new daemon (or the reverse) fails cleanly
//! and the hook falls back to passthrough.

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 5;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Request {
    pub v: u32,
    #[serde(flatten)]
    pub op: Op,
}

impl Request {
    pub fn new(op: Op) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            op,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    Ping,
    /// PreToolUse: what the agent asked for and what it was rewritten to.
    LedgerPre(LedgerPre),
    /// PostToolUse / PostToolUseFailure: what the agent received.
    LedgerPost(LedgerPost),
    /// Aggregated ledger rows.
    Gain(GainQuery),
    /// `rma exec`: look up / lead / wait for a cacheable run. Reply data: [`CacheReply`].
    /// After `lead`, the same connection must send `CacheEnd` (or disconnect).
    CacheBegin(CacheBegin),
    CacheEnd(CacheEnd),
    /// A command or tool that may write started / finished in a repo.
    WriterBegin(WriterEvent),
    WriterEnd(WriterEvent),
    /// Context of a session was compacted/cleared/resumed: forget what agents "have seen".
    Compacted {
        session_id: String,
    },
    /// F1b: may this Read be answered with "unchanged"? Reply data: [`ReadReply`].
    ReadCheck(ReadEvent),
    /// F1b: the agent received this Read's content.
    ReadDelivered(ReadEvent),
    BudgetCheck(BudgetQuery),
    BoardPost(BoardPost),
    BoardQuery(BoardQuery),
    /// Full output of a cached entry (MCP `rma_recall`). Entries holding secrets are not
    /// returned: the caller's identity isn't known over MCP.
    Recall {
        entry_id: i64,
    },
    /// True the first time `key` is seen by this daemon run (e.g. one handoff denial).
    Once {
        key: String,
    },
    /// Proxy (phase 2): who sent a model request, found from the `tool_use_id`s of the
    /// tool results it carries (newest first). Reply data: `Option<`[`Attribution`]`>`.
    ProxyAttribute {
        tool_use_ids: Vec<String>,
    },
    /// Proxy: real token usage of one model request.
    ProxyUsage(ProxyUsage),
    /// Real usage per agent (`gain --usage`). Reply data: `Vec<`[`UsageGain`]`>`.
    ProxyGain(GainQuery),
    /// A Claude Code process (one terminal, any account) is alive. Sent every few seconds
    /// by its `rma mcp --peers` server. Reply data: [`Peer`].
    PeerBeat(PeerBeat),
    /// The peer left (its MCP server's stdin closed).
    PeerBye {
        pid: u32,
    },
    /// Live peers, oldest first. Reply data: `Vec<`[`Peer`]`>`.
    PeerList,
    /// Message to other peers. Reply data: [`MsgSent`].
    MsgSend(MsgSend),
    /// Undelivered messages for this peer, oldest first, marked delivered.
    /// Reply data: `Vec<`[`Msg`]`>`.
    MsgFetch {
        pid: u32,
    },
    Shutdown,
}

/// How long after its last beat a peer counts as gone.
pub const PEER_TTL_MS: i64 = 30_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PeerBeat {
    /// The Claude Code process (`$CLAUDE_PID`, else the MCP server's parent). Stable across
    /// `/clear`, unlike the session id.
    pub pid: u32,
    pub session_id: Option<String>,
    /// `rma account` name (`default` for `~/.claude`).
    pub account: String,
    pub cwd: Option<String>,
    /// True when messages reach this peer as channel notifications (its MCP server pushes
    /// them); false when they wait for its next hook or `rma_inbox` call.
    pub push: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Peer {
    /// Address: `<account>:<pid>`.
    pub id: String,
    pub pid: u32,
    pub session_id: Option<String>,
    pub account: String,
    pub cwd: Option<String>,
    pub push: bool,
    pub started_ms: i64,
    pub last_seen_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MsgSend {
    /// Sender's pid; `None` for a person (`rma send`).
    pub from_pid: Option<u32>,
    /// `*`/`all`, an account name, a peer id (`work:1234`), a pid, or a session id prefix.
    pub to: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MsgSent {
    /// Recipient peer ids.
    pub to: Vec<String>,
    pub redacted: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Msg {
    pub id: i64,
    pub ts_ms: i64,
    /// Sender's peer id, or `you` for a person at a terminal.
    pub from: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Attribution {
    pub session_id: String,
    pub agent: String,
    pub agent_type: Option<String>,
    pub repo: Option<String>,
}

/// One request through the proxy. Token counts are the API's own `usage` figures.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ProxyUsage {
    pub ts_ms: i64,
    /// `tool_use` (from tool result ids), `header` (session header only) or `none`.
    pub attribution: String,
    pub session_id: Option<String>,
    pub agent: Option<String>,
    pub agent_type: Option<String>,
    pub repo: Option<String>,
    pub path: String,
    pub model: Option<String>,
    /// The model the client asked for when routing (P5) changed it.
    pub routed_from: Option<String>,
    pub status: u16,
    pub input_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    /// Bytes of request body removed by tool-result dedup (P2).
    pub dedup_saved_bytes: u64,
    pub dedup_blocks: u64,
    pub request_bytes: u64,
    pub duration_ms: u64,
}

/// Real usage grouped per agent (and repo with `by_repo`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UsageGain {
    pub session_id: Option<String>,
    pub agent: Option<String>,
    pub agent_type: Option<String>,
    pub repo: Option<String>,
    pub requests: u64,
    pub input_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub dedup_saved_bytes: u64,
    pub dedup_blocks: u64,
    pub routed: u64,
    pub errors: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CacheBegin {
    /// Who shares entries (depends on `cache.scope`).
    pub scope_id: String,
    pub key: String,
    pub repo: String,
    pub session_id: String,
    pub agent: String,
    pub agent_type: Option<String>,
    pub tool_use_id: String,
    pub cmd: String,
    pub ttl_ms: u64,
    /// Same-agent repeats get a pointer instead of the output.
    pub repeat_pointer: bool,
    /// Ledger only: the caller couldn't use the cache (key error, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bypass_reason: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CacheEnd {
    /// Key recomputed after the run; `None` if it couldn't be computed.
    pub key_after: Option<String>,
    pub stdout_b64: String,
    pub stderr_b64: String,
    pub exit_code: i32,
    pub duration_ms: u64,
    /// The caller judged the result storable (exit code, size).
    pub storable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CachedOutput {
    pub entry_id: i64,
    pub stdout_b64: String,
    pub stderr_b64: String,
    pub exit_code: i32,
    pub producer_session: String,
    pub producer_agent: String,
    pub producer_agent_type: Option<String>,
    pub age_ms: i64,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CacheReply {
    /// Serve this output. `pointer`: same agent already has it; print the short notice.
    /// `waited`: it came from an identical run that was in flight.
    Hit {
        entry: CachedOutput,
        pointer: bool,
        waited: bool,
        same_agent: bool,
    },
    /// Run it, then send `CacheEnd` on this connection.
    Lead,
    /// Run it without caching.
    Bypass { reason: String },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct WriterEvent {
    pub repo: String,
    pub session_id: String,
    pub agent: String,
    pub tool_use_id: String,
    /// `bash` (bumps the repo epoch) or `edit` (only opens a write window).
    pub kind: String,
    pub background: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ReadEvent {
    pub session_id: String,
    pub agent: String,
    pub path: String,
    /// `offset:limit` as requested (empty = whole file).
    pub range: String,
    /// File stat signature at the time of the call.
    pub sig: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ReadReply {
    pub dedup: bool,
    pub since_ms: i64,
}

pub fn b64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub fn unb64(s: &str) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .unwrap_or_default()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LedgerPre {
    pub ts_ms: i64,
    pub session_id: String,
    pub agent: String,
    pub agent_type: Option<String>,
    pub tool_use_id: String,
    pub tool_name: String,
    pub cwd: Option<String>,
    pub original_cmd: Option<String>,
    pub final_cmd: Option<String>,
    /// True when RTK rewrote the command.
    pub rtk_rewritten: bool,
    /// `wrapped` or `bypass` at pre time; the daemon later records hit/miss/wait.
    pub cache_status: String,
    /// Why a call was not wrapped (`compound`, `not-allowed`, …); stored in `cache_note`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LedgerPost {
    pub ts_ms: i64,
    pub session_id: String,
    pub agent: String,
    pub agent_type: Option<String>,
    pub tool_use_id: String,
    pub tool_name: String,
    pub final_cmd: Option<String>,
    /// Bytes the agent received (after RTK filtering).
    pub output_bytes: Option<u64>,
    pub duration_ms: Option<u64>,
    pub failed: bool,
    /// The payload's cwd (for the per-repo breakdown when no PreToolUse row exists).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GainQuery {
    pub session_id: Option<String>,
    /// Group by repository as well (`gain --by-repo`).
    #[serde(default)]
    pub by_repo: bool,
    /// Only rows newer than this (ms since epoch).
    pub since_ms: Option<i64>,
}

/// A finding shared between agents working in the same repo.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BoardPost {
    pub repo: String,
    pub session_id: Option<String>,
    pub author: String,
    pub topic: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BoardQuery {
    pub repo: String,
    pub topic: Option<String>,
    /// Case-insensitive substring of topic or text.
    pub contains: Option<String>,
    pub limit: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BoardEntry {
    pub id: i64,
    pub ts_ms: i64,
    pub author: String,
    pub topic: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BudgetQuery {
    pub session_id: String,
    pub agent: String,
    pub is_main: bool,
    /// Sent by the caller (it just loaded the config), so changes apply without a restart.
    pub limits: crate::config::BudgetConfig,
    /// Report a level the first time this agent reaches it (`BudgetStatus::newly`).
    pub notify: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BudgetStatus {
    pub agent_tokens: u64,
    pub session_tokens: u64,
    /// Every session on this machine, last 24 hours.
    #[serde(default)]
    pub global_tokens: u64,
    pub level: crate::budget::Level,
    pub scope: crate::budget::Scope,
    /// With `notify`: true the first time this agent is told about this level.
    pub newly: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AgentGain {
    /// Repository root (only filled when grouping by repo; `None` = outside any repo).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub session_id: String,
    pub agent: String,
    pub agent_type: Option<String>,
    pub calls: u64,
    pub rtk_rewritten_calls: u64,
    pub output_bytes: u64,
    /// Calls that were Read (the rest are Bash).
    pub read_calls: u64,
    /// RTK correlation (best effort, from RTK's history.db): calls with a unique match,
    /// calls left unattributed because several ledger rows could have produced the row.
    pub rtk_matched_calls: u64,
    pub rtk_ambiguous_calls: u64,
    /// Rewritten calls served by the rma cache (rtk did not run for them).
    pub rtk_cached_calls: u64,
    /// RTK's own estimates (chars / 4) for matched calls: before and after its filters.
    pub rtk_input_tokens: u64,
    pub rtk_output_tokens: u64,
    pub rtk_saved_tokens: u64,
    pub cache_hits: u64,
    /// `rma exec` segments that asked the cache, and those it served (hit, pointer or
    /// wait). A read-only chain has several segments per call; hit rate = served / asked.
    #[serde(default)]
    pub cache_segments: u64,
    #[serde(default)]
    pub served_segments: u64,
    /// Bytes not re-sent thanks to same-agent pointers (token saving).
    pub pointer_saved_bytes: u64,
    /// Execution time avoided by hits and waits (time saving, no token saving).
    pub saved_ms: u64,
    pub first_ts_ms: i64,
    pub last_ts_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Response {
    pub v: u32,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub data: serde_json::Value,
}

impl Response {
    pub fn ok(data: serde_json::Value) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            ok: true,
            error: None,
            data,
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            ok: false,
            error: Some(msg.into()),
            data: serde_json::Value::Null,
        }
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_round_trip_is_flat_json() {
        let req = Request::new(Op::Ping);
        let line = serde_json::to_string(&req).unwrap();
        assert_eq!(line, r#"{"v":5,"op":"ping"}"#);
        assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), req);
    }

    #[test]
    fn ledger_pre_round_trip() {
        let req = Request::new(Op::LedgerPre(LedgerPre {
            session_id: "s".into(),
            agent: "main".into(),
            tool_use_id: "t".into(),
            cache_status: "bypass".into(),
            ..Default::default()
        }));
        let line = serde_json::to_string(&req).unwrap();
        assert!(line.contains(r#""op":"ledger_pre""#));
        assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), req);
    }
}
