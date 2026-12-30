#![cfg(unix)]
//! Run the real command against local stand-ins. No provider credentials or network.
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
};

fn executable(home: &Path, name: &str, body: &str) {
    let path = home.join(name);
    fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("config.toml"),
        "[collaboration]\nrequire_user_approval = true\nmax_rounds = 3\n",
    )
    .unwrap();
    executable(
        root,
        "claude",
        r#"
echo "$@" > "$RMA_HOME/claude.args"
cat > "$RMA_HOME/claude.prompt"
printf '%s\n' '{"type":"result","session_id":"claude-test","result":"CLAUDE_VIEW","usage":{"input_tokens":10,"output_tokens":2}}'
"#,
    );
    executable(
        root,
        "codex",
        r#"
echo "$@" > "$RMA_HOME/codex.args"
cat > "$RMA_HOME/codex.prompt"
printf '%s\n' '{"type":"thread.started","thread_id":"codex-test"}' '{"type":"item.completed","item":{"type":"agent_message","text":"CODEX_VIEW"}}' '{"type":"turn.completed","usage":{"input_tokens":11,"cached_input_tokens":1,"output_tokens":3}}'
"#,
    );
    dir
}
fn run(root: &Path, args: &[&str], input: &str) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rma"))
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
        .env("HOME", root)
        .env("RMA_HOME", root)
        .current_dir(root)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let output = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{output}");
    output
}
#[test]
fn independent_then_critique_after_restart() {
    let dir = fixture();
    let root = dir.path();
    let session = &["chat", "--resume"];
    let out = run(root, &["chat"], "/debate Is this a good plan?\n");
    assert!(
        out.contains("CLAUDE_VIEW") && out.contains("CODEX_VIEW"),
        "{out}"
    );
    let prompt = |name: &str| fs::read_to_string(root.join(format!("{name}.prompt"))).unwrap();
    for a in ["claude", "codex"] {
        let p = prompt(a);
        assert!(p.contains("good plan") && !p.contains("_VIEW"), "{p}");
    }
    let out = run(root, session, "/round\n");
    assert!(prompt("claude").contains("CODEX_VIEW"), "{out}");
    assert!(prompt("codex").contains("CLAUDE_VIEW"), "{out}");
    for agent in ["claude", "codex"] {
        let args = fs::read_to_string(root.join(format!("{agent}.args"))).unwrap();
        assert!(
            args.contains("resume") && args.contains(&format!("{agent}-test")),
            "{args}"
        );
        assert!(!prompt(agent).contains("PRIVATE_ROOM_A"));
    }
    let out = run(root, session, "/history\n");
    assert!(
        out.contains("CLAUDE_VIEW") && out.contains("CODEX_VIEW"),
        "{out}"
    );
}
#[cfg(target_os = "linux")]
#[test]
fn a_closed_terminal_stops_the_agent_and_leaves_the_turn_to_go_on_with() {
    let dir = fixture();
    let root = dir.path();
    // Names its session at once, starts a tool, then works for a long time.
    executable(
        root,
        "claude",
        r#"
echo $$ > "$RMA_HOME/claude.pid"
cat > /dev/null
printf '%s\n' '{"type":"system","subtype":"init","session_id":"early-s","model":"claude-test"}'
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"a.rs"}}]}}'
sleep 30
printf '%s\n' '{"type":"result","session_id":"early-s","result":"LATE","usage":{"input_tokens":1,"output_tokens":1}}'
"#,
    );
    let mut rma = Command::new(env!("CARGO_BIN_EXE_rma"))
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
        .env("HOME", root)
        .env("RMA_HOME", root)
        .current_dir(root)
        .args(["chat", "--agents", "claude"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    rma.stdin
        .as_mut()
        .unwrap()
        .write_all(b"/claude work\n")
        .unwrap();
    let pid_file = root.join("claude.pid");
    let wait = |ok: &dyn Fn() -> bool| {
        let t = std::time::Instant::now();
        while !ok() && t.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        ok()
    };
    let chats = root.join("chats");
    let state = || {
        fs::read_dir(&chats)
            .into_iter()
            .flatten()
            .flatten()
            .find_map(|d| fs::read_to_string(d.path().join("agents/claude/state.json")).ok())
            .unwrap_or_default()
    };
    assert!(
        wait(&|| state().contains("early-s")),
        "session kept at once: {}",
        state()
    );
    // The terminal closes: rma dies without a word.
    rma.kill().unwrap();
    rma.wait().unwrap();
    let pid = fs::read_to_string(&pid_file).unwrap().trim().to_string();
    let alive = || {
        Path::new(&format!("/proc/{pid}")).exists()
            && !fs::read_to_string(format!("/proc/{pid}/stat"))
                .unwrap_or_default()
                .contains(") Z ")
    };
    assert!(wait(&|| !alive()), "the agent stopped with rma");
    let st = state();
    assert!(st.contains("\"working\"") && st.contains("early-s"), "{st}");
    let (m, working) = rma_collab::store::cut_off(&chats, root).expect("offered to go on");
    assert_eq!(working, ["claude"]);
    assert!(m.agents == ["claude"]);
}

#[test]
fn agents_write_temporary_files_in_the_conversation_not_in_tmp() {
    let dir = fixture();
    let root = dir.path();
    executable(
        root,
        "claude",
        r#"
cat > /dev/null
echo "$TMPDIR|$CLAUDE_CODE_TMPDIR" > "$RMA_HOME/claude.tmp"
printf '%s\n' '{"type":"result","session_id":"c","result":"CLAUDE_VIEW","usage":{"input_tokens":1,"output_tokens":1}}'
"#,
    );
    run(root, &["chat"], "/claude hi\n");
    let got = fs::read_to_string(root.join("claude.tmp")).unwrap();
    let (tmp, claude) = got.trim().split_once('|').unwrap();
    assert_eq!(tmp, claude);
    assert!(
        tmp.starts_with(&root.display().to_string()) && tmp.ends_with("/tmp"),
        "{tmp}"
    );
}

#[test]
fn an_agent_called_by_name_answers_alone() {
    let dir = fixture();
    let root = dir.path();
    let out = run(root, &["chat"], "Codex, look at the layout\n");
    assert!(
        out.contains("CODEX_VIEW") && !out.contains("CLAUDE_VIEW"),
        "{out}"
    );
    assert!(!root.join("claude.prompt").exists());
    let prompt = fs::read_to_string(root.join("codex.prompt")).unwrap();
    assert!(prompt.contains("Codex, look at the layout"), "{prompt}");
}

#[test]
fn directed_message_redacts_and_isolates_failure() {
    let dir = fixture();
    let root = dir.path();
    let session = &["chat", "--resume"];
    let out = run(root, &["chat"], "/ask claude api_key=0123456789abcdef\n");
    assert!(!out.contains("0123456789abcdef"));
    assert!(!root.join("codex.prompt").exists());
    let prompt = fs::read_to_string(root.join("claude.prompt")).unwrap();
    assert!(!prompt.contains("0123456789abcdef"));
    executable(root, "claude", "echo secret-diagnostic >&2; exit 1");
    let out = run(root, session, "/all Hello\n");
    assert!(
        out.contains("CODEX_VIEW") && !out.contains("secret-diagnostic"),
        "{out}"
    );
}

#[test]
fn canary_stays_in_its_conversation() {
    let dir = fixture();
    let root = dir.path();
    let canary = "PRIVATE_ROOM_A_7473";
    run(root, &["chat"], &format!("/all {canary}\n"));
    let prompt = |name: &str| fs::read_to_string(root.join(format!("{name}.prompt"))).unwrap();
    assert!(prompt("claude").contains(canary));
    for input in ["/debate Public question\n", "/round\n", "/history\n"] {
        let command: &[&str] = if input.starts_with("/debate") {
            &["chat"]
        } else {
            &["chat", "--resume"]
        };
        let out = run(root, command, input);
        assert!(!out.contains(canary));
        for name in ["claude", "codex"] {
            assert!(!prompt(name).contains(canary));
        }
    }
}

#[test]
fn fork_preserves_history_without_reusing_native_sessions() {
    let dir = fixture();
    let root = dir.path();
    run(
        root,
        &["chat"],
        "/debate first\n/checkpoint begin\n/round\n",
    );
    let list = run(root, &["chat", "list"], "");
    let id = list.split_whitespace().next().unwrap();
    let result = run(root, &["chat", "restore", id, "begin"], "");
    let fork = result.split_whitespace().last().unwrap();
    assert_ne!(fork, id);
    let json = run(root, &["chat", "export", fork, "--json"], "");
    let data: serde_json::Value = serde_json::from_str(&json).unwrap();
    let messages = data["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert!(messages
        .iter()
        .all(|m| m["conversation_id"] == fork && m["round"].as_u64().unwrap() <= 1));
    run(root, &["chat", "--resume", fork], "/round\n");
    for name in ["claude", "codex"] {
        let args = fs::read_to_string(root.join(format!("{name}.args"))).unwrap();
        assert!(!args.contains("resume"), "{args}");
    }
    let md = run(root, &["chat", "export", id], "");
    assert!(md.contains("CLAUDE_VIEW") && md.contains("CODEX_VIEW"));
    run(root, &["chat", "delete", fork, "--yes"], "");
    let list = run(root, &["chat", "list"], "");
    assert!(!list.contains(fork) && list.contains(id));
}

#[test]
fn manual_prompt_honors_session_privacy_after_restart() {
    let dir = fixture();
    let root = dir.path();
    run(
        root,
        &["chat", "--anonymize"],
        "/all Contact ana@example.org\n/claude private_canary\n",
    );
    run(
        root,
        &["chat", "--resume"],
        "/codex Contact ana@example.org\n",
    );
    run(
        root,
        &["chat", "prompt", "web", "--output", "request.md"],
        "",
    );
    for path in ["request.md", "codex.prompt"] {
        let p = fs::read_to_string(root.join(path)).unwrap();
        assert!(
            !p.contains("private_canary") && !p.contains("ana@example.org"),
            "{p}"
        );
        assert!(p.contains("[EMAIL_1]"), "{p}");
    }
    let out = run(root, &["chat", "import", "web", "-"], "WEB_VIEW");
    assert!(out.contains("added"), "{out}");
    run(root, &["chat", "--resume"], "/round\n");
    assert!(fs::read_to_string(root.join("codex.prompt"))
        .unwrap()
        .contains("WEB_VIEW"));
}

#[test]
fn automatic_rounds_end_with_one_moderator_and_filter_by_recipient() {
    let dir = fixture();
    let root = dir.path();
    run(
        root,
        &[
            "chat",
            "send",
            "--auto",
            "--rounds",
            "2",
            "/debate",
            "One question",
        ],
        "",
    );
    let json = run(root, &["chat", "export", "--json"], "");
    let data: serde_json::Value = serde_json::from_str(&json).unwrap();
    let ms = data["messages"].as_array().unwrap();
    assert_eq!(ms.len(), 6, "{json}");
    assert_eq!(ms[5]["type"], "moderation");
    assert_eq!(ms[5]["round"], 2);
    let out = run(
        root,
        &[
            "chat",
            "show",
            "from=codex",
            "to=claude",
            "round=2",
            "type=critique",
        ],
        "",
    );
    assert!(
        out.contains("CODEX_VIEW") && !out.contains("CLAUDE_VIEW"),
        "{out}"
    );
}

#[test]
fn resume_cannot_silently_broadcast_to_unselected_agents() {
    let dir = fixture();
    let root = dir.path();
    run(root, &["chat"], "/all old question\n");
    let out = Command::new(env!("CARGO_BIN_EXE_rma"))
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
        .env("HOME", root)
        .env("RMA_HOME", root)
        .current_dir(root)
        .args([
            "chat",
            "send",
            "-s",
            "last",
            "--agents",
            "claude",
            "private follow-up",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("participants differ"));
    let history = run(root, &["chat", "export", "--json"], "");
    assert!(!history.contains("private follow-up"));
}

#[test]
fn access_is_the_agents_own_unless_reduced() {
    let dir = fixture();
    let root = dir.path();
    let args = |n: &str| fs::read_to_string(root.join(format!("{n}.args"))).unwrap();
    let out = run(root, &["chat"], "/all x\n");
    assert!(out.contains("reads, edits and runs commands"), "{out}");
    assert!(args("claude").contains("acceptEdits") && !args("claude").contains("--safe-mode"));
    assert!(args("codex").contains("workspace-write"));
    run(root, &["chat", "--resume", "--access", "none"], "/all y\n");
    assert!(args("claude").contains("no access to files"));
    assert!(args("codex").contains("shell_tool") && args("codex").contains("read-only"));
    // A session that had tools is not continued without them.
    assert!(!args("claude").contains("claude-test") && !args("codex").contains("codex-test"));
}

#[test]
fn edits_and_refusals_are_reported() {
    let dir = fixture();
    let root = dir.path();
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    assert!(Command::new("git")
        .arg("init")
        .arg("-q")
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    executable(
        root,
        "claude",
        r#"cat > /dev/null; echo new > made.txt
printf '%s\n' '{"type":"result","session_id":"s","result":"DONE","permission_denials":[{"tool_name":"Bash","tool_input":{"command":"npm publish"}}]}'"#,
    );
    let out = Command::new(env!("CARGO_BIN_EXE_rma"))
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
        .env("HOME", root)
        .env("RMA_HOME", root)
        .current_dir(&repo)
        .args(["chat", "send", "/claude make a file"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("claude changed: made.txt"), "{err}");
    assert!(err.contains("Bash(npm publish)"), "{err}");
}

#[test]
fn a_terminal_gets_markdown_and_live_activity() {
    let dir = fixture();
    let root = dir.path();
    executable(
        root,
        "claude",
        r#"
cat > /dev/null
printf '%s\n' '{"type":"assistant","parent_tool_use_id":null,"message":{"usage":{"input_tokens":7},"content":[{"type":"tool_use","name":"Read","input":{"file_path":"src/x.rs"}}]}}' '{"type":"user","message":{"content":"FILE-BODY"}}' '{"type":"result","session_id":"s","result":"**bold** \u001b[2Jtail\n\n| a | b |\n|---|---|\n| 1 | 2 |\n<notes>\nquestion @user: \u001b[31mwhy\n</notes>","usage":{"input_tokens":10,"output_tokens":2}}'
"#,
    );
    let show = |color: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_rma"))
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .env("HOME", root)
            .env("RMA_HOME", root)
            .env(color, "1")
            .current_dir(root)
            .args(["chat", "send", "--agents", "claude", "/all", "hi"])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            err.contains("Read src/x.rs") && !err.contains("FILE-BODY"),
            "{err}"
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let out = show("CLICOLOR_FORCE");
    assert!(
        out.contains("\x1b[1mbold\x1b[0m") && out.contains("┼"),
        "{out}"
    );
    // The agent's own escape codes never reach the terminal.
    assert!(
        !out.contains("\x1b[2J") && !out.contains("\x1b[31mwhy"),
        "{out}"
    );
    let out = show("NO_COLOR");
    assert!(out.contains("**bold**") && !out.contains('\x1b'), "{out}");
}

#[test]
fn only_the_users_rules_reach_claude_code() {
    let dir = fixture();
    let root = dir.path();
    let args = || fs::read_to_string(root.join("claude.args")).unwrap();
    run(
        root,
        &["chat"],
        "/allow Bash(npm test *)\n/allow --bad\n/ask claude hi\n",
    );
    assert!(
        args().contains(r#"{"permissions":{"allow":["Bash(npm test *)"]}}"#),
        "{}",
        args()
    );
    run(root, &["chat", "--resume"], "/ask claude again\n");
    assert!(args().contains("npm test"), "kept with the conversation");
    run(root, &["chat"], "/ask claude hi\n");
    assert!(
        !args().contains("--settings"),
        "another conversation has none"
    );
    run(
        root,
        &["chat", "--access", "read", "--allow", "Bash(x *)"],
        "/ask claude hi\n",
    );
    assert!(
        !args().contains("--settings"),
        "access read stays read-only"
    );
}

// ---------------------------------------------------------------- rma mcp --team

struct Mcp {
    child: std::process::Child,
    out: std::io::BufReader<std::process::ChildStdout>,
    n: u32,
}

impl Mcp {
    fn new(root: &Path, inside: bool) -> Self {
        let mut c = Command::new(env!("CARGO_BIN_EXE_rma"));
        c.env_clear();
        if inside {
            c.env("RMA_CHAT_AGENT", "1");
        }
        let mut child = c
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .env("HOME", root)
            .env("RMA_HOME", root)
            .current_dir(root)
            .args(["mcp", "--team"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = std::io::BufReader::new(child.stdout.take().unwrap());
        Self { child, out, n: 0 }
    }
    fn rpc(&mut self, method: &str, params: serde_json::Value) -> serde_json::Value {
        use std::io::BufRead;
        self.n += 1;
        let m =
            serde_json::json!({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params});
        writeln!(self.child.stdin.as_mut().unwrap(), "{m}").unwrap();
        let mut l = String::new();
        self.out.read_line(&mut l).unwrap();
        serde_json::from_str(&l).unwrap()
    }
    /// Text and whether it is an error.
    fn call(&mut self, name: &str, args: serde_json::Value) -> (String, bool) {
        let r = self.rpc(
            "tools/call",
            serde_json::json!({"name": name, "arguments": args}),
        );
        let r = &r["result"];
        (
            r["content"][0]["text"].as_str().unwrap().into(),
            r["isError"].as_bool().unwrap(),
        )
    }
}

/// A stand-in that follows the team protocol.
fn team_member(root: &Path, slow: bool) {
    let wait = if slow { "sleep 30" } else { ":" };
    executable(
        root,
        "claude",
        &format!(
            r#"
echo "$@" >> "$RMA_HOME/claude.args"
p=$(cat); printf '%s\n' "$p" >> "$RMA_HOME/claude.prompt"
case "$p" in
  *"Plan the team"*) n='task @claude: DO-IT' ;;
  *"Examine the plan"*) n='done' ;;
  *"Every task is approved"*) n='achieved' ;;
  *"now, completely"*) {wait}; n='finished: ok' ;;
  *) n='approve' ;;
esac
printf '{{"type":"result","session_id":"s","result":"REPORT\\n<notes>\\n%s\\n</notes>","usage":{{"input_tokens":1,"output_tokens":1}},"permission_denials":[{{"tool_name":"Bash","tool_input":{{"command":"npm test"}}}}]}}\n' "$n"
"#
        ),
    );
}

#[test]
fn another_client_asks_an_agent_over_mcp() {
    use serde_json::json;
    let dir = fixture();
    let root = dir.path();
    let mut m = Mcp::new(root, false);
    let r = m.rpc("initialize", json!({"protocolVersion": "2025-06-18"}));
    assert_eq!(r["result"]["serverInfo"]["name"], "rma-team");
    let (t, bad) = m.call(
        "ask_agent",
        json!({"agent": "codex", "question": "IS-IT-FINE"}),
    );
    assert!(
        !bad && t.contains("CODEX_VIEW") && t.contains("finished"),
        "{t}"
    );
    let args = fs::read_to_string(root.join("codex.args")).unwrap();
    assert!(args.contains("read-only"), "asking never edits: {args}");
    let p = fs::read_to_string(root.join("codex.prompt")).unwrap();
    assert!(p.contains("IS-IT-FINE") && p.contains("over MCP"), "{p}");
    // The next question goes on in the same session, and only news is shown.
    let (t, _) = m.call(
        "ask_agent",
        json!({"agent": "codex", "question": "AND-NOW"}),
    );
    assert_eq!(t.matches("CODEX_VIEW").count(), 1, "{t}");
    assert!(fs::read_to_string(root.join("codex.args"))
        .unwrap()
        .contains("codex-test"));
    let (t, bad) = m.call("ask_agent", json!({"agent": "gemini", "question": "x"}));
    assert!(bad && t.contains("claude, codex"), "{t}");
}

#[test]
fn a_team_runs_over_mcp_and_its_client_cant_widen_permissions() {
    use serde_json::json;
    let dir = fixture();
    let root = dir.path();
    fs::write(root.join("config.toml"), "").unwrap();
    team_member(root, false);
    let mut m = Mcp::new(root, false);
    let goal = json!({"goal": "THE-GOAL", "agents": ["claude"]});
    let (t, bad) = m.call("team_start", goal);
    assert!(!bad, "{t}");
    let (t2, _) = m.call("team_status", json!({"wait_seconds": 20}));
    let t = t + &t2;
    assert!(
        t.contains("the goal is reached") && t.contains("[closed] claude: DO-IT"),
        "{t}"
    );
    assert!(t.contains("Bash(npm test) (only the user can allow"), "{t}");
    let (t, bad) = m.call("team_say", json!({"text": "/allow Bash(rm *)"}));
    assert!(bad && t.contains("the user's"), "{t}");
    assert!(!fs::read_to_string(root.join("claude.args"))
        .unwrap()
        .contains("--settings"));
    // Inside an agent of a conversation there is no team to start.
    let mut inner = Mcp::new(root, true);
    assert_eq!(
        inner.rpc("tools/list", json!({}))["result"]["tools"],
        json!([])
    );
    assert!(inner.call("team_start", json!({"goal": "x"})).1);
}

#[test]
fn a_team_stops_with_its_client_and_goes_on_later() {
    use serde_json::json;
    let dir = fixture();
    let root = dir.path();
    fs::write(root.join("config.toml"), "").unwrap();
    team_member(root, true);
    let mut m = Mcp::new(root, false);
    m.call("team_start", json!({"goal": "G", "agents": ["claude"]}));
    let (t, _) = m.call("team_status", json!({"wait_seconds": 1}));
    assert!(t.contains("working"), "{t}");
    // Another client on the same project waits its turn.
    let mut other = Mcp::new(root, false);
    let (t, bad) = other.call("team_start", json!({"goal": "H", "agents": ["claude"]}));
    assert!(bad && t.contains("already working"), "{t}");
    let start = std::time::Instant::now();
    // A call still waiting when the client leaves gets its answer.
    let ask = json!({"jsonrpc": "2.0", "id": 99, "method": "tools/call",
        "params": {"name": "team_status", "arguments": {"wait_seconds": 60}}});
    writeln!(m.child.stdin.as_mut().unwrap(), "{ask}").unwrap();
    drop(m.child.stdin.take());
    let mut l = String::new();
    std::io::BufRead::read_line(&mut m.out, &mut l).unwrap();
    assert!(
        l.contains("\"id\":99") && l.contains("stopped before"),
        "{l}"
    );
    assert!(m.child.wait().unwrap().success());
    assert!(start.elapsed().as_secs() < 12);
    team_member(root, false);
    let (t, bad) = other.call(
        "team_say",
        json!({"conversation": "last", "text": "ALSO-THIS"}),
    );
    assert!(!bad, "{t}");
    let (t2, _) = other.call("team_status", json!({"wait_seconds": 20}));
    assert!((t.clone() + &t2).contains("the goal is reached"), "{t}{t2}");
    assert!(fs::read_to_string(root.join("claude.prompt"))
        .unwrap()
        .contains("ALSO-THIS"));
}

#[test]
fn thinking_together_shows_one_voice() {
    use serde_json::json;
    let dir = fixture();
    let root = dir.path();
    let out = run(
        root,
        &["chat", "--mode", "fusion"],
        "IS-IT-FINE\n/history type=draft\n",
    );
    // The judge's answer once; the drafts only on request.
    assert_eq!(out.matches("FUSION → ").count(), 1, "{out}");
    assert_eq!(out.matches(" · draft").count(), 2, "{out}");
    for a in ["claude", "codex"] {
        let args = fs::read_to_string(root.join(format!("{a}.args"))).unwrap();
        assert!(
            args.contains("read-only") || args.contains("Read,Grep,Glob"),
            "{args}"
        );
    }
    let mut m = Mcp::new(root, false);
    let (t, bad) = m.call("think_together", json!({"question": "HARD-ONE"}));
    assert!(
        !bad && t.contains("· fusion ·") && !t.contains("· draft"),
        "{t}"
    );
}

#[test]
fn rma_one_is_one_voice() {
    let dir = fixture();
    let root = dir.path();
    let out = run(root, &["one", "what", "is", "this"], "");
    assert_eq!(out.matches("FUSION → ").count(), 1, "{out}");
    assert!(
        !out.contains("CLAUDE → ") && !out.contains("CODEX → "),
        "{out}"
    );
}

#[test]
fn a_permission_question_goes_through_the_mcp_server() {
    let dir = fixture();
    let asks = dir.path().join("asks");
    fs::create_dir(&asks).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rma"))
        .args(["mcp", "--ask"])
        .arg(&asks)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"approve","arguments":{{"tool_name":"Bash","input":{{"command":"adb devices"}}}}}}}}"#).unwrap();
    let q = loop {
        let mut files = fs::read_dir(&asks).unwrap().flatten().map(|f| f.path());
        if let Some(f) = files.find(|f| f.extension().is_some_and(|x| x == "ask")) {
            break f;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    fs::write(q.with_extension("answer"), "allow").unwrap();
    let mut line = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(child.stdout.take().unwrap()),
        &mut line,
    )
    .unwrap();
    assert!(
        line.contains(r#"\"behavior\":\"allow\""#) && line.contains("adb devices"),
        "{line}"
    );
    drop(stdin);
    child.wait().unwrap();
}
