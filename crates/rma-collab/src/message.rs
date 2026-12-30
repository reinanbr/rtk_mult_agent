//! The message envelope.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Sender / recipient name of the human.
pub const USER: &str = "user";
/// Sender of notices rma itself writes (errors, checkpoints).
pub const SYSTEM: &str = "rma";
/// Sender of the answers made of several agents' (fusion mode).
pub const FUSION: &str = "fusion";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    UserMessage,
    AgentResponse,
    Question,
    Answer,
    Critique,
    Agreement,
    Disagreement,
    Hypothesis,
    Evidence,
    Summary,
    ContextUpdate,
    Moderation,
    /// Team mode: planning, a task's work, its review, the check of the whole goal.
    Plan,
    Work,
    Review,
    Check,
    /// Fusion mode: an answer or criticism behind the one the user gets.
    Draft,
    Error,
}

impl Kind {
    pub const ALL: [Kind; 18] = [
        Kind::UserMessage,
        Kind::AgentResponse,
        Kind::Question,
        Kind::Answer,
        Kind::Critique,
        Kind::Agreement,
        Kind::Disagreement,
        Kind::Hypothesis,
        Kind::Evidence,
        Kind::Summary,
        Kind::ContextUpdate,
        Kind::Moderation,
        Kind::Plan,
        Kind::Work,
        Kind::Review,
        Kind::Check,
        Kind::Draft,
        Kind::Error,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::UserMessage => "user_message",
            Kind::AgentResponse => "agent_response",
            Kind::Question => "question",
            Kind::Answer => "answer",
            Kind::Critique => "critique",
            Kind::Agreement => "agreement",
            Kind::Disagreement => "disagreement",
            Kind::Hypothesis => "hypothesis",
            Kind::Evidence => "evidence",
            Kind::Summary => "summary",
            Kind::ContextUpdate => "context_update",
            Kind::Moderation => "moderation",
            Kind::Plan => "plan",
            Kind::Work => "work",
            Kind::Review => "review",
            Kind::Check => "check",
            Kind::Draft => "draft",
            Kind::Error => "error",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

impl FromStr for Kind {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> anyhow::Result<Self> {
        Kind::ALL
            .into_iter()
            .find(|k| k.as_str() == s)
            .ok_or_else(|| {
                let all: Vec<_> = Kind::ALL.iter().map(|k| k.as_str()).collect();
                anyhow::anyhow!("unknown message type {s:?} (one of: {})", all.join(", "))
            })
    }
}

/// Tokens of one turn, as reported by the agent's CLI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    /// All input, cached or not.
    pub input: u64,
    pub cached: u64,
    pub output: u64,
}

impl Usage {
    pub fn total(&self) -> u64 {
        self.input + self.output
    }
    pub fn add(&mut self, o: Usage) {
        self.input += o.input;
        self.cached += o.cached;
        self.output += o.output;
    }
}

/// One line of `messages.jsonl`. Never rewritten: summaries are new messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    /// `m0001`, unique in the conversation, in order.
    pub id: String,
    pub conversation_id: String,
    pub sender: String,
    pub recipients: Vec<String>,
    #[serde(rename = "type")]
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// Round of the run it belongs to; 0 outside runs.
    #[serde(default)]
    pub round: u32,
    /// Run (one `/all`, one `/debate`, …) it belongs to; 0 outside runs.
    #[serde(default)]
    pub run: u32,
    pub content: String,
    pub timestamp: String,
    /// Where an imported contribution came from ("ChatGPT Web").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// A second message with the same key is dropped (retries, double imports).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedup_key: Option<String>,
    /// Model and effort that wrote it ("claude-opus-5-6 · high effort").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl Message {
    pub fn seq(&self) -> u32 {
        parse_id(&self.id).unwrap_or(0)
    }
    pub fn is_for(&self, who: &str) -> bool {
        self.recipients.iter().any(|r| r == who)
    }
}

pub fn format_id(seq: u32) -> String {
    format!("m{seq:04}")
}

/// `m0004`, `m4` or `msg_004` → 4.
pub fn parse_id(id: &str) -> Option<u32> {
    let n = id.strip_prefix("msg_").or_else(|| id.strip_prefix('m'))?;
    n.parse().ok().filter(|&n| n > 0)
}

/// What the author provides; the store adds id, conversation and time.
#[derive(Debug, Clone)]
pub struct Draft {
    pub sender: String,
    pub recipients: Vec<String>,
    pub kind: Kind,
    pub reply_to: Option<String>,
    pub round: u32,
    pub run: u32,
    pub content: String,
    pub origin: Option<String>,
    pub usage: Option<Usage>,
    pub dedup_key: Option<String>,
    pub model: Option<String>,
}

impl Draft {
    pub fn new(sender: &str, recipients: Vec<String>, kind: Kind, content: &str) -> Self {
        Self {
            sender: sender.into(),
            recipients,
            kind,
            reply_to: None,
            round: 0,
            run: 0,
            content: content.into(),
            origin: None,
            usage: None,
            dedup_key: None,
            model: None,
        }
    }
    pub fn reply_to(mut self, id: Option<String>) -> Self {
        self.reply_to = id;
        self
    }
    pub fn at(mut self, run: u32, round: u32) -> Self {
        self.run = run;
        self.round = round;
        self
    }
}

/// ISO-8601, UTC, seconds.
pub fn timestamp(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, s) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

pub fn now() -> String {
    let ms = rma_core::protocol::now_ms();
    let mut stamp = timestamp(ms);
    stamp.pop();
    format!("{stamp}.{:03}Z", ms.rem_euclid(1000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps() {
        assert_eq!(timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(timestamp(951_782_400_000), "2000-02-29T00:00:00Z");
        assert_eq!(timestamp(1_798_590_190_999), "2026-12-30T00:23:10Z");
    }

    #[test]
    fn ids_and_kinds() {
        assert_eq!(parse_id("m0004"), Some(4));
        assert_eq!(parse_id("m4"), Some(4));
        assert_eq!(parse_id("msg_004"), Some(4));
        assert_eq!(parse_id("m0"), None);
        assert_eq!(parse_id("meu"), None);
        for k in Kind::ALL {
            assert_eq!(k.as_str().parse::<Kind>().unwrap(), k);
            assert_eq!(serde_json::to_value(k).unwrap(), k.as_str());
        }
        assert!("nope".parse::<Kind>().is_err());
    }
}
