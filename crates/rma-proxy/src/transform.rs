//! Request-body inspection and the opt-in transforms (docs/PROXY_DESIGN.md §2).
//!
//! Every function here is deterministic over the request: the same conversation prefix
//! always produces the same output, so a transformed prefix sent on turn N is sent
//! byte-for-byte the same way on turn N+1 and the prompt cache keeps working.

use serde_json::Value;
use std::collections::HashMap;

/// `tool_use_id`s of the tool results in a Messages request, newest first.
pub fn tool_use_ids(body: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(msgs) = body.get("messages").and_then(Value::as_array) else {
        return out;
    };
    for m in msgs.iter().rev() {
        let Some(blocks) = m.get("content").and_then(Value::as_array) else {
            continue;
        };
        for b in blocks.iter().rev() {
            if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                if let Some(id) = b.get("tool_use_id").and_then(Value::as_str) {
                    out.push(id.to_string());
                }
            }
        }
    }
    out
}

/// Text of a tool result's content: a string, or text-only blocks joined. `None` when it
/// holds anything else (images, documents): those are never replaced.
fn result_text(content: &Value) -> Option<String> {
    match content {
        Value::String(s) => Some(s.clone()),
        Value::Array(blocks) => {
            let mut s = String::new();
            for b in blocks {
                if b.get("type").and_then(Value::as_str) != Some("text") {
                    return None;
                }
                s.push_str(b.get("text").and_then(Value::as_str)?);
                s.push('\n');
            }
            Some(s)
        }
        _ => None,
    }
}

/// Short description of the call that produced a tool result: `Bash "git status"`.
fn describe_call(name: &str, input: &Value) -> String {
    let arg = ["command", "file_path", "pattern", "path", "url", "query"]
        .iter()
        .find_map(|k| input.get(*k).and_then(Value::as_str));
    match arg {
        Some(a) => {
            let mut a: String = a.chars().take(80).collect();
            if a.len() < input.to_string().len() && a.chars().count() == 80 {
                a.push('…');
            }
            format!("{name} \"{a}\"")
        }
        None => name.to_string(),
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DedupStats {
    pub blocks: u64,
    pub saved_bytes: u64,
}

/// P2: replace every tool result whose text equals an earlier tool result's text in the
/// same request (at least `min_bytes`) with a one-line reference to the earlier call.
/// Errors (`is_error`) and non-text results are left alone. The earlier result stays in
/// the conversation, so nothing the model saw is lost.
pub fn dedup_tool_results(body: &mut Value, min_bytes: usize) -> DedupStats {
    let mut stats = DedupStats::default();
    let Some(msgs) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return stats;
    };
    // tool_use_id → description of the call, from assistant tool_use blocks.
    let mut calls: HashMap<String, String> = HashMap::new();
    // content hash → description of the first call that returned it.
    let mut seen: HashMap<[u8; 32], String> = HashMap::new();
    for m in msgs.iter_mut() {
        let Some(blocks) = m.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        for b in blocks.iter_mut() {
            match b.get("type").and_then(Value::as_str) {
                Some("tool_use") => {
                    if let (Some(id), Some(name)) = (
                        b.get("id").and_then(Value::as_str),
                        b.get("name").and_then(Value::as_str),
                    ) {
                        let input = b.get("input").cloned().unwrap_or(Value::Null);
                        calls.insert(id.to_string(), describe_call(name, &input));
                    }
                }
                Some("tool_result") => {
                    if b.get("is_error").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    let Some(text) = b.get("content").and_then(result_text) else {
                        continue;
                    };
                    if text.len() < min_bytes {
                        continue;
                    }
                    let h = *blake3::hash(text.as_bytes()).as_bytes();
                    let id = b
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    match seen.get(&h) {
                        Some(first) => {
                            let note = format!(
                                "[rma proxy: same output as the earlier {first} result above \
                                 ({} bytes); not repeated]",
                                text.len()
                            );
                            stats.blocks += 1;
                            stats.saved_bytes += text.len().saturating_sub(note.len()) as u64;
                            b["content"] = Value::String(note);
                        }
                        None => {
                            let d = calls
                                .get(&id)
                                .cloned()
                                .unwrap_or_else(|| "tool call".into());
                            seen.insert(h, d);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    stats
}

/// P5: the model to use for a request from an agent of type `agent_type`, if routing
/// changes it. Returns the model the client asked for.
pub fn route(
    body: &mut Value,
    agent_type: Option<&str>,
    table: &std::collections::BTreeMap<String, String>,
) -> Option<String> {
    let target = table.get(agent_type?)?;
    let current = body.get("model").and_then(Value::as_str)?.to_string();
    if &current == target {
        return None;
    }
    body["model"] = Value::String(target.clone());
    Some(current)
}

/// Effort levels from least to most reasoning.
const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// P6: lower `output_config.effort` to `target` when the request asks for more. Returns
/// the level the client asked for when it changed. Never adds the field (a model without
/// effort support would reject it) and never raises it.
pub fn lower_effort(body: &mut Value, target: &str) -> Option<String> {
    let want = EFFORTS.iter().position(|e| *e == target)?;
    let current = body
        .get("output_config")?
        .get("effort")?
        .as_str()?
        .to_string();
    let have = EFFORTS.iter().position(|e| *e == current)?;
    if have <= want {
        return None;
    }
    body["output_config"]["effort"] = Value::String(target.to_string());
    Some(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn convo(out1: &str, out2: &str) -> Value {
        json!({
            "model": "claude-sonnet-5-5",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "tu_1", "name": "Bash", "input": {"command": "git status"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "tu_1", "content": out1}
                ]},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "tu_2", "name": "Bash", "input": {"command": "git status"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "tu_2",
                     "content": [{"type": "text", "text": out2}], "cache_control": {"type": "ephemeral"}}
                ]}
            ]
        })
    }

    #[test]
    fn ids_newest_first() {
        assert_eq!(tool_use_ids(&convo("a", "b")), ["tu_2", "tu_1"]);
        assert!(tool_use_ids(&json!({"model": "x"})).is_empty());
    }

    #[test]
    fn identical_results_are_replaced_and_the_rest_is_kept() {
        let big = "x".repeat(2000);
        let mut body = convo(&big, &big);
        // Same text in both, as text blocks (the second is already an array).
        body["messages"][2]["content"][0]["content"] = json!([{"type": "text", "text": big}]);
        let st = dedup_tool_results(&mut body, 1024);
        assert_eq!(st.blocks, 1);
        assert!(st.saved_bytes > 1900);
        let r = &body["messages"][4]["content"][0];
        assert!(r["content"]
            .as_str()
            .unwrap()
            .starts_with("[rma proxy: same output as the earlier Bash \"git status\" result"));
        assert_eq!(r["cache_control"], json!({"type": "ephemeral"}), "kept");
        assert_eq!(
            body["messages"][2]["content"][0]["content"][0]["text"], big,
            "first stays"
        );
    }

    #[test]
    fn small_different_or_error_results_are_untouched() {
        let mut small = convo("same", "same");
        assert_eq!(dedup_tool_results(&mut small, 1024).blocks, 0);
        let big = "y".repeat(2000);
        let mut diff = convo(&big, &"z".repeat(2000));
        assert_eq!(dedup_tool_results(&mut diff, 1024).blocks, 0);
        let mut err = convo(&big, &big);
        err["messages"][4]["content"][0]["is_error"] = json!(true);
        assert_eq!(dedup_tool_results(&mut err, 1024).blocks, 0);
    }

    #[test]
    fn dedup_is_stable_as_the_conversation_grows() {
        let big = "q".repeat(3000);
        let mut turn1 = convo(&big, &big);
        dedup_tool_results(&mut turn1, 1024);
        let mut turn2 = convo(&big, &big);
        turn2["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"role": "assistant", "content": "done"}));
        dedup_tool_results(&mut turn2, 1024);
        let a = turn1["messages"].as_array().unwrap();
        let b = &turn2["messages"].as_array().unwrap()[..a.len()];
        assert_eq!(a, b, "the prefix sent earlier is reproduced exactly");
    }

    #[test]
    fn routing_by_agent_type() {
        let mut t = std::collections::BTreeMap::new();
        t.insert("Explore".to_string(), "claude-haiku-5-5".to_string());
        let mut body = json!({"model": "claude-sonnet-5-5"});
        assert_eq!(route(&mut body, Some("general-purpose"), &t), None);
        assert_eq!(route(&mut body, None, &t), None);
        assert_eq!(
            route(&mut body, Some("Explore"), &t).as_deref(),
            Some("claude-sonnet-5-5")
        );
        assert_eq!(body["model"], "claude-haiku-5-5");
        assert_eq!(route(&mut body, Some("Explore"), &t), None, "already");
    }

    #[test]
    fn effort_is_only_lowered() {
        let mut b = json!({"model": "m", "output_config": {"effort": "medium"}});
        assert_eq!(lower_effort(&mut b, "low").as_deref(), Some("medium"));
        assert_eq!(b["output_config"]["effort"], "low");
        let mut b = json!({"output_config": {"effort": "low"}});
        assert_eq!(lower_effort(&mut b, "medium"), None, "never raised");
        assert_eq!(b["output_config"]["effort"], "low");
        let mut b = json!({"model": "m"});
        assert_eq!(lower_effort(&mut b, "low"), None, "never added");
        assert!(b.get("output_config").is_none());
        let mut b = json!({"output_config": {"effort": "weird"}});
        assert_eq!(
            lower_effort(&mut b, "low"),
            None,
            "unknown level left alone"
        );
        let mut b = json!({"output_config": {"effort": "high"}});
        assert_eq!(
            lower_effort(&mut b, "bogus"),
            None,
            "unknown target ignored"
        );
    }
}
