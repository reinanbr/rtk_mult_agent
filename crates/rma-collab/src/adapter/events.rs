//! Convert vendor JSON into bounded display events, never into conversation messages.
use super::*;
use crate::activity::{tail, PlanItem, PlanState, Tool};
use crate::privacy::printable;

fn clean(s: &str) -> String {
    rma_core::redact::redact(&printable(s)).0
}

fn line(s: &str) -> String {
    clean(s)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(160)
        .collect()
}

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn target(t: &Turn, s: &str) -> String {
    line(&s.replace(
        &format!("{}{}", t.cwd.display(), std::path::MAIN_SEPARATOR),
        "",
    ))
}

#[derive(Default)]
pub(super) struct Preview {
    bash: std::collections::HashSet<String>,
    block: String,
    stopped: bool,
    checked: Option<Instant>,
    sent: String,
    dirty: bool,
}

impl Preview {
    fn push(&mut self, delta: &str, live: Live) {
        if self.stopped || delta.is_empty() {
            return;
        }
        if (self.block.len() + delta.len()) as u64 > MAX_OUTPUT {
            self.stopped = true;
            return;
        }
        self.block.push_str(delta);
        self.dirty = true;
        self.show(false, live);
    }

    // Rate-limit before scanning. Until the message ends, keep its unfinished
    // word private: a prefix may not match any credential pattern yet.
    pub(super) fn finish(&mut self, live: Live) {
        self.checked = None;
        self.show(true, live);
    }

    fn show(&mut self, complete: bool, live: Live) {
        if !self.dirty
            || (self
                .checked
                .is_some_and(|at| at.elapsed() < Duration::from_millis(100)))
        {
            return;
        }
        self.checked = Some(Instant::now());
        self.dirty = !complete;
        let text = &self.block;
        // Stop at the first line tag, even if a later tag arrives.
        let end = text
            .match_indices(crate::context::NOTES_OPEN)
            .map(|(at, _)| at)
            .find(|&at| {
                text[..at]
                    .rsplit('\n')
                    .next()
                    .is_none_or(|line| line.trim().is_empty())
            })
            .unwrap_or_else(|| {
                if complete {
                    text.len()
                } else {
                    text.rfind(char::is_whitespace).unwrap_or(0)
                }
            });
        let next = tail(clean(&text[..end]).trim());
        if !next.is_empty() && next != self.sent {
            self.sent.clone_from(&next);
            live(Some(Activity::Text { tail: next }));
        }
    }

    pub(super) fn claude(&mut self, v: &Value, t: &Turn, live: Live) {
        let parent = v["parent_tool_use_id"].as_str().map(line);
        let emit = |a| live(Some(a));
        match string(&v["type"]) {
            "system" if v["subtype"] == "api_retry" => emit(Activity::Retry {
                attempt: v["attempt"].as_u64().unwrap_or_default() as u32,
                max: v["max_retries"].as_u64().unwrap_or_default() as u32,
                wait_ms: v["retry_delay_ms"].as_u64().unwrap_or_default(),
                why: line(string(&v["error"])),
            }),
            "stream_event" if parent.is_none() => {
                let e = &v["event"];
                match string(&e["type"]) {
                    "message_start" => {
                        self.block.clear();
                        self.stopped = false;
                        self.dirty = false;
                    }
                    "message_stop" => self.show(true, live),
                    "content_block_start" if e["content_block"]["type"] == "thinking" => {
                        emit(Activity::Thinking { summary: None })
                    }
                    "content_block_delta" if e["delta"]["type"] == "text_delta" => {
                        self.push(string(&e["delta"]["text"]), live)
                    }
                    _ => {}
                }
            }
            "assistant" | "user" => {
                edited(&v["tool_use_result"], t, live);
                for c in v["message"]["content"].as_array().into_iter().flatten() {
                    match string(&c["type"]) {
                        "tool_use" => {
                            let id = string(&c["id"]);
                            if c["name"] == "Bash" && !id.is_empty() {
                                self.bash.insert(id.to_owned());
                            }
                            emit(Activity::ToolStarted {
                                id: line(id),
                                parent: parent.clone(),
                                tool: Tool::named(&line(string(&c["name"]))),
                                target: target(t, tool_target(&c["input"])),
                            });
                            if parent.is_none() && c["name"] == "TodoWrite" {
                                plan(&c["input"]["todos"], live);
                            }
                        }
                        "tool_result" => {
                            let content = &c["content"];
                            let text = content.as_str().map(String::from).unwrap_or_else(|| {
                                content
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .filter_map(|b| b["text"].as_str())
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            });
                            let id = string(&c["tool_use_id"]);
                            let failed = c["is_error"] == true;
                            let exit = if self.bash.remove(id) && failed {
                                content.as_str().and_then(bash_exit)
                            } else {
                                None
                            };
                            ended(live, &line(id), !failed, exit, &text);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

// Claude Code prefixes failed Bash output with a status line.
fn bash_exit(text: &str) -> Option<i32> {
    let digits = text.lines().next()?.strip_prefix("Exit code ")?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<i32>().ok().filter(|n| *n > 0)
}

pub(super) fn command_text(command: &str) -> &str {
    let Some((shell, body)) = command.split_once(" -lc ") else {
        return command;
    };
    if shell.contains(char::is_whitespace)
        || !matches!(
            shell.rsplit('/').next(),
            Some("bash" | "sh" | "zsh" | "dash" | "ksh" | "fish")
        )
    {
        return command;
    }
    for quote in ['"', char::from(39)] {
        if let Some(inner) = body.strip_prefix(quote).and_then(|s| s.strip_suffix(quote)) {
            return inner;
        }
    }
    body
}

fn ended(live: Live, id: &str, ok: bool, exit: Option<i32>, output: &str) {
    let output = tail(&clean(output));
    if !output.is_empty() {
        live(Some(Activity::ToolOutput {
            id: id.into(),
            tail: output.clone(),
        }));
    }
    live(Some(Activity::ToolEnded {
        id: id.into(),
        ok,
        exit,
        summary: if ok {
            String::new()
        } else {
            line(output.lines().next_back().unwrap_or_default())
        },
    }));
}

/// Lines an edit of Claude Code added and removed, from the patch its result carries.
fn edited(result: &Value, t: &Turn, live: Live) {
    let Some(path) = result["filePath"].as_str() else {
        return;
    };
    let hunks = result["structuredPatch"].as_array().into_iter().flatten();
    let lines = hunks.filter_map(|h| h["lines"].as_array()).flatten();
    let (mut added, mut removed) = (0, 0);
    for l in lines {
        match string(l).as_bytes().first() {
            Some(b'+') => added += 1,
            Some(b'-') => removed += 1,
            _ => {}
        }
    }
    if added + removed > 0 {
        live(Some(Activity::Edited {
            path: target(t, path),
            added,
            removed,
        }));
    }
}

fn plan(items: &Value, live: Live) {
    if let Some(items) = items.as_array() {
        let items = items
            .iter()
            .take(100)
            .map(|i| PlanItem {
                text: line(i["text"].as_str().unwrap_or_else(|| string(&i["content"]))),
                state: match string(&i["status"]) {
                    "completed" => PlanState::Done,
                    "in_progress" => PlanState::Active,
                    _ if i["completed"] == true => PlanState::Done,
                    _ => PlanState::Pending,
                },
            })
            .collect();
        live(Some(Activity::Plan { items }));
    }
}

pub(super) fn codex(
    v: &Value,
    t: &Turn,
    live: Live,
    open: &mut std::collections::HashSet<String>,
) -> u64 {
    let i = &v["item"];
    let done = v["type"] == "item.completed";
    if !done && v["type"] != "item.started" {
        return 0;
    }
    let (tool, what) = match string(&i["type"]) {
        "command_execution" => {
            let c = string(&i["command"]);
            (Tool::Run, command_text(c).into())
        }
        "file_change" => (
            Tool::Edit,
            i["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c["path"].as_str())
                .collect::<Vec<_>>()
                .join(", "),
        ),
        "web_search" => (Tool::Web, tool_target(i).into()),
        "tool_call" if i["tool"] == "exec" => return 0, // The nested command carries its output.
        "mcp_tool_call" | "tool_call" => (
            Tool::Other(line(string(&i["tool"]))),
            string(&i["server"]).into(),
        ),
        "reasoning" => {
            live(Some(Activity::Thinking {
                summary: i["text"].as_str().map(line),
            }));
            return 0;
        }
        "todo_list" | "plan" => {
            plan(&i["items"], live);
            return 0;
        }
        // A remark on its way, not its answer: no part of what it will say.
        "agent_message" if done && i["phase"] == "commentary" => {
            live(Some(Activity::Thinking {
                summary: Some(line(string(&i["text"]))).filter(|s| !s.is_empty()),
            }));
            return 0;
        }
        _ => return 0,
    };
    let id = line(string(&i["id"]));
    let id = id.as_str();
    let start = open.insert(id.into());
    if start {
        live(Some(Activity::ToolStarted {
            id: id.into(),
            parent: None,
            tool,
            target: target(t, &what),
        }));
    }
    if done {
        open.remove(id);
        let exit = i["exit_code"].as_i64().and_then(|n| n.try_into().ok());
        let ok = !matches!(string(&i["status"]), "failed" | "declined" | "cancelled")
            && i["error"].is_null()
            && i["result"]["isError"] != true
            && exit.is_none_or(|n| n == 0);
        ended(
            live,
            id,
            ok,
            exit,
            i["aggregated_output"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| i["error"]["message"].as_str())
                .or_else(|| i["error"].as_str())
                .unwrap_or_else(|| string(&i["result"]["content"][0]["text"])),
        );
    }
    u64::from(start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn bash_status_must_be_the_whole_first_line() {
        assert_eq!(bash_exit("Exit code 3\nExit code 7"), Some(3));
        for text in [
            "output\nExit code 7",
            "Exit code 7 extra",
            "Exit code +7",
            "Exit code 0",
            "Exit code 999999999999",
        ] {
            assert_eq!(bash_exit(text), None);
        }
    }

    #[test]
    fn only_strip_the_shell_and_one_matching_quote_pair() {
        assert_eq!(command_text(r#"/bin/bash -lc "echo 'x'""#), "echo 'x'");
        assert_eq!(command_text(r#"zsh -lc 'echo "x"'"#), r#"echo "x""#);
        assert_eq!(command_text("sh -lc 'unfinished"), "'unfinished");
        for raw in [
            "grep -lc 'x'",
            "echo bash -lc x",
            "'quoted'",
            "mybash -lc x",
        ] {
            assert_eq!(command_text(raw), raw);
        }
    }

    #[test]
    fn throttled_text_flushes_only_when_changed() {
        let mut p = Preview::default();
        let events = RefCell::new(Vec::new());
        let live = |e| events.borrow_mut().push(e);
        p.push("Ready sk-ant-abcdefgh", &live);
        assert_eq!(
            events.borrow().as_slice(),
            &[Some(Activity::Text {
                tail: "Ready".into()
            })]
        );
        p.checked = Instant::now().checked_add(Duration::from_secs(1));
        for c in "ijklmnopqrstuvwxyz \x1b[2J ok\n  <notes>private".chars() {
            p.push(&c.to_string(), &live);
        }
        assert_eq!(events.borrow().len(), 1);
        p.finish(&live);
        p.finish(&live);
        assert_eq!(events.borrow().len(), 2);
        assert_eq!(
            events.borrow()[1],
            Some(Activity::Text {
                tail: "Ready [REDACTED] [2J ok".into()
            })
        );
    }

    #[test]
    fn vendor_events() {
        let t = Turn {
            allow: vec![],
            read_only: true,
            system: String::new(),
            prompt: String::new(),
            session: None,
            cwd: ".".into(),
            timeout: Duration::from_secs(1),
            choice: Default::default(),
            tmp: None,
            started: Default::default(),
            asks: None,
            network: false,
        };
        let events = RefCell::new(vec![]);
        let live = |e: Option<Activity>| events.borrow_mut().push(e.unwrap());
        let mut preview = Preview::default();
        for l in include_str!("../../../../tests/fixtures/activity/claude.jsonl").lines() {
            preview.claude(&serde_json::from_str(l).unwrap(), &t, &live);
        }
        for (tool, failed) in [("Read", true), ("Bash", false)] {
            let call = serde_json::json!({"type":"assistant","message":{"content":[
                {"type":"tool_use","id":"negative","name":tool}
            ]}});
            let result = serde_json::json!({"type":"user","message":{"content":[
                {"type":"tool_result","tool_use_id":"negative","is_error":failed,"content":"Exit code 7"}
            ]}});
            preview.claude(&call, &t, &live);
            preview.claude(&result, &t, &live);
            assert!(matches!(
                events.borrow().last(),
                Some(Activity::ToolEnded { exit: None, .. })
            ));
        }
        let fake = serde_json::json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"fake","is_error":true,"content":"Exit code 7"}
        ]}});
        preview.claude(&fake, &t, &live);
        assert!(events
            .borrow()
            .iter()
            .any(|e| matches!(e, Activity::ToolEnded{id,exit:None,ok:false,..} if id=="fake")));
        preview.finish(&live);
        let mut open = Default::default();
        let mut calls = 0;
        for l in include_str!("../../../../tests/fixtures/activity/codex.jsonl").lines() {
            calls += codex(&serde_json::from_str(l).unwrap(), &t, &live, &mut open);
        }
        assert_eq!(calls, 2);
        assert!(open.is_empty());
        let events = events.into_inner();
        assert!(events.iter().any(|e| matches!(e, Activity::ToolStarted{tool:Tool::Edit, target,..} if target=="sample.txt")));
        assert!(events
            .iter()
            .any(|e| matches!(e, Activity::ToolOutput{id, tail} if id=="item_2" && tail=="hello")));
        let mut redacted = false;
        for e in &events {
            if let Activity::Text { tail } = e {
                assert!(
                    !tail.contains("sk-ant")
                        && !tail.contains("private")
                        && !tail.contains('\x1b')
                        && !tail.contains("OK")
                );
                redacted |= tail.contains("[REDACTED]");
            }
        }
        assert!(redacted);
        assert!(events
            .iter()
            .any(|e| matches!(e,Activity::ToolStarted{parent:Some(p),..} if p=="parent")));
        assert!(events
            .iter()
            .any(|e| matches!(e,Activity::ToolEnded{ok:false,exit:Some(1),summary,..} if summary=="failed")));
        assert!(events.iter().any(|e| matches!(
            e,
            Activity::ToolEnded {
                ok: true,
                exit: Some(0),
                ..
            }
        )));
        assert!(events
            .iter()
            .any(|e| matches!(e, Activity::Retry { attempt: 3, .. })));
    }

    #[test]
    fn an_edit_says_how_much_changed() {
        let t = Turn {
            allow: vec![],
            read_only: false,
            system: String::new(),
            prompt: String::new(),
            session: None,
            cwd: "/work".into(),
            timeout: Duration::from_secs(1),
            choice: Default::default(),
            tmp: None,
            started: Default::default(),
            asks: None,
            network: false,
        };
        let sep = std::path::MAIN_SEPARATOR;
        // Shape recorded from Claude Code 2.1.358.
        let v = serde_json::json!({"type": "user", "parent_tool_use_id": null,
            "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]},
            "tool_use_result": {"filePath": format!("/work{sep}a.txt"), "structuredPatch": [
                {"lines": [" one", "-two", "+TWO", "+2b", " three"]}]}});
        let events = RefCell::new(vec![]);
        Preview::default().claude(&v, &t, &|e| events.borrow_mut().extend(e));
        let want = Activity::Edited {
            path: "a.txt".into(),
            added: 2,
            removed: 1,
        };
        assert_eq!(events.borrow()[0], want);
    }
}
