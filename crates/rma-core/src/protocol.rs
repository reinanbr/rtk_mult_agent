//! Daemon wire protocol: one JSON object per line, request then response, over a Unix
//! socket. Versioned so an old hook talking to a new daemon (or the reverse) fails cleanly
//! and the hook falls back to passthrough.

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;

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
    Shutdown,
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
    /// `hit`, `miss`, `wait`, `bypass` (only `bypass` until M2).
    pub cache_status: String,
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
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GainQuery {
    pub session_id: Option<String>,
    /// Only rows newer than this (ms since epoch).
    pub since_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AgentGain {
    pub session_id: String,
    pub agent: String,
    pub agent_type: Option<String>,
    pub calls: u64,
    pub rtk_rewritten_calls: u64,
    pub output_bytes: u64,
    /// Sum of raw bytes where known (RTK correlation, M3). `None` until then.
    pub raw_bytes: Option<u64>,
    pub cache_hits: u64,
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
        assert_eq!(line, r#"{"v":1,"op":"ping"}"#);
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
