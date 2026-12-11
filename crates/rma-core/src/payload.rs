//! Claude Code hook payload (stdin JSON). Every field is optional: the hook must never
//! fail because Claude Code added, renamed or dropped a field.

use crate::agent::AgentId;
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct HookPayload {
    pub session_id: Option<String>,
    pub transcript_path: Option<String>,
    pub cwd: Option<String>,
    pub hook_event_name: Option<String>,
    pub permission_mode: Option<String>,
    pub tool_name: Option<String>,
    pub tool_input: Value,
    pub tool_response: Value,
    pub tool_use_id: Option<String>,
    pub duration_ms: Option<u64>,
    pub agent_id: Option<String>,
    pub agent_type: Option<String>,
    // SubagentStop
    pub stop_hook_active: Option<bool>,
    pub last_assistant_message: Option<String>,
    pub agent_transcript_path: Option<String>,
    // SessionStart
    pub source: Option<String>,
}

impl HookPayload {
    pub fn parse(bytes: &[u8]) -> serde_json::Result<Self> {
        serde_json::from_slice(bytes)
    }

    pub fn event(&self) -> &str {
        self.hook_event_name.as_deref().unwrap_or("")
    }

    pub fn tool(&self) -> &str {
        self.tool_name.as_deref().unwrap_or("")
    }

    pub fn agent(&self) -> AgentId {
        AgentId::new(
            self.session_id.clone().unwrap_or_default(),
            self.agent_id.as_deref(),
        )
    }

    /// `tool_input.command` for Bash calls.
    pub fn command(&self) -> Option<&str> {
        self.tool_input.get("command").and_then(Value::as_str)
    }

    pub fn run_in_background(&self) -> bool {
        self.tool_input
            .get("run_in_background")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    /// Bytes of output the agent received from a Bash call (stdout + stderr), if the
    /// response has the Bash shape `{stdout, stderr, ...}`. A failed call's response is a
    /// plain string; its length is returned instead.
    pub fn bash_output_bytes(&self) -> Option<u64> {
        match &self.tool_response {
            Value::Object(m) => {
                let len = |k: &str| m.get(k).and_then(Value::as_str).map_or(0, str::len);
                if m.contains_key("stdout") || m.contains_key("stderr") {
                    Some((len("stdout") + len("stderr")) as u64)
                } else {
                    None
                }
            }
            Value::String(s) => Some(s.len() as u64),
            _ => None,
        }
    }

    /// Estimated size of what the tool returned to the model: Bash stdout+stderr, Read
    /// file content, otherwise the serialized response. `None` if there is no response.
    pub fn tool_output_bytes(&self) -> Option<u64> {
        if self.tool_response.is_null() {
            return None;
        }
        if self.tool() == "Bash" {
            return self.bash_output_bytes();
        }
        if let Some(c) = self
            .tool_response
            .pointer("/file/content")
            .and_then(Value::as_str)
        {
            return Some(c.len() as u64);
        }
        match &self.tool_response {
            Value::String(s) => Some(s.len() as u64),
            v => Some(v.to_string().len() as u64),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> HookPayload {
        let path = format!(
            "{}/../../tests/fixtures/claude-code-2.1.345/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
        HookPayload::parse(&bytes).unwrap()
    }

    #[test]
    fn main_agent_bash_call_has_no_agent_id() {
        let p = fixture("pre_tool_use_bash_main");
        assert_eq!(p.event(), "PreToolUse");
        assert_eq!(p.tool(), "Bash");
        assert_eq!(p.command(), Some("echo probe-replace"));
        assert!(p.agent().is_main());
    }

    #[test]
    fn subagent_bash_call_carries_agent_id_and_parent_session() {
        let sub = fixture("pre_tool_use_bash_subagent");
        let main = fixture("pre_tool_use_bash_main");
        assert_eq!(sub.agent_type.as_deref(), Some("general-purpose"));
        assert_eq!(sub.agent().agent, "aed1bdbd8276c42ec");
        assert_eq!(sub.session_id, main.session_id);
    }

    #[test]
    fn subagent_lifecycle_ids_match_tool_calls() {
        let start = fixture("subagent_start");
        let stop = fixture("subagent_stop_first");
        let call = fixture("pre_tool_use_bash_subagent");
        assert_eq!(start.agent_id, call.agent_id);
        assert_eq!(stop.agent_id, call.agent_id);
        assert_eq!(stop.stop_hook_active, Some(false));
        assert_eq!(
            fixture("subagent_stop_after_block").stop_hook_active,
            Some(true)
        );
    }

    #[test]
    fn post_tool_use_bash_output_bytes() {
        let p = fixture("post_tool_use_bash_subagent");
        assert_eq!(p.bash_output_bytes(), Some("a.txt".len() as u64));
        // The rewritten command is what PostToolUse reports.
        let r = fixture("post_tool_use_bash_rewritten");
        assert_eq!(r.command(), Some("echo FROM_B"));
    }

    #[test]
    fn unknown_and_missing_fields_are_tolerated() {
        let p = HookPayload::parse(br#"{"brand_new_field": 1}"#).unwrap();
        assert_eq!(p.event(), "");
        assert!(p.command().is_none());
        assert!(p.bash_output_bytes().is_none());
    }
}
