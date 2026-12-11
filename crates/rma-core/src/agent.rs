use serde::{Deserialize, Serialize};
use std::fmt;

/// Label used for tool calls made by the main (orchestrator) agent.
///
/// Claude Code omits `agent_id` on those calls; subagent calls carry it
/// (verified with Claude Code 2.1.345, see docs/VERIFIED_ASSUMPTIONS.md §2).
pub const MAIN_AGENT: &str = "main";

/// Who made a tool call: the session plus the subagent id, or [`MAIN_AGENT`].
///
/// Subagents share their parent's `session_id`, so `(session_id, agent)` is unique.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AgentId {
    pub session_id: String,
    /// Subagent id, or `"main"`.
    pub agent: String,
}

impl AgentId {
    pub fn new(session_id: impl Into<String>, agent_id: Option<&str>) -> Self {
        let agent = match agent_id {
            Some(a) if !a.is_empty() => a.to_string(),
            _ => MAIN_AGENT.to_string(),
        };
        Self {
            session_id: session_id.into(),
            agent,
        }
    }

    pub fn is_main(&self) -> bool {
        self.agent == MAIN_AGENT
    }
}

impl fmt::Display for AgentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let short: String = self.session_id.chars().take(8).collect();
        write!(f, "{short}/{}", self.agent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_empty_agent_id_is_main() {
        assert!(AgentId::new("s", None).is_main());
        assert!(AgentId::new("s", Some("")).is_main());
        let sub = AgentId::new("s", Some("aed1"));
        assert!(!sub.is_main());
        assert_eq!(sub.agent, "aed1");
    }

    #[test]
    fn display_shortens_session() {
        let a = AgentId::new("f586cf63-f595-4984", Some("x"));
        assert_eq!(a.to_string(), "f586cf63/x");
    }
}
