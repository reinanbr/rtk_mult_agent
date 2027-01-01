#![cfg(unix)]
//! End-to-end: the real `rma` binary handling recorded hook payloads, talking to a real
//! daemon (in-process, on a temp socket), calling a fake or the real `rtk`.

use rma_daemon::{serve, store::Store, DaemonOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

struct Harness {
    dir: tempfile::TempDir,
    rt: tokio::runtime::Runtime,
    daemon: Option<tokio::task::JoinHandle<anyhow::Result<rma_daemon::ServeOutcome>>>,
}

impl Harness {
    /// Passthrough tests: cache off, so RTK's output must come back byte for byte.
    fn new(rtk_binary: &str) -> Self {
        Self::with_config(rtk_binary, "[cache]\nenabled = false\n")
    }

    fn with_config(rtk_binary: &str, extra: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("rma");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.toml"),
            format!("[daemon]\nautostart = false\n[rtk]\nbinary = \"{rtk_binary}\"\n{extra}"),
        )
        .unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let opts = DaemonOptions {
            socket: home.join("rmad.sock"),
            lock: home.join("rmad.lock"),
            db: home.join("rma.db"),
            idle_timeout: None,
            retention_days: 0,
            limits: Default::default(),
        };
        let daemon = Some(rt.spawn(serve(opts)));
        let h = Self { dir, rt, daemon };
        let client = h.client();
        for _ in 0..100 {
            if client.ping() {
                return h;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("daemon did not start");
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("rma")
    }

    fn client(&self) -> rma_core::client::Client {
        rma_core::client::Client::new(self.home().join("rmad.sock"), Duration::from_secs(2))
    }

    /// Run `rma hook claude` with `payload` on stdin.
    fn hook(&self, payload: &str) -> std::process::Output {
        self.hook_for("claude", payload)
    }

    fn hook_for(&self, host: &str, payload: &str) -> std::process::Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_rma"))
            .args(["hook", host])
            .env("RMA_HOME", self.home())
            .env("RMA_CONFIG", self.home().join("config.toml"))
            // Keep a real rtk's own tracking away from the user's history.db.
            .env("RTK_DB_PATH", self.dir.path().join("rtk-history.db"))
            // And the user's own Claude settings away from permission checks.
            .env("CLAUDE_CONFIG_DIR", self.dir.path().join("claude-config"))
            .env_remove("CLAUDE_PROJECT_DIR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    /// Run a shell command line (as the agent's Bash tool would) in `cwd`.
    fn sh(&self, cmd: &str, cwd: &Path, path_prefix: Option<&Path>) -> std::process::Output {
        let mut path = std::env::var("PATH").unwrap_or_default();
        if let Some(p) = path_prefix {
            path = format!("{}:{path}", p.display());
        }
        Command::new("sh")
            .args(["-c", cmd])
            .current_dir(cwd)
            .env("PATH", path)
            .env("RMA_HOME", self.home())
            .env("RMA_CONFIG", self.home().join("config.toml"))
            .env("RTK_DB_PATH", self.dir.path().join("rtk-history.db"))
            .output()
            .unwrap()
    }

    fn store(&self) -> Store {
        Store::open(&self.home().join("rma.db")).unwrap()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = self.client().call(rma_core::protocol::Op::Shutdown);
        if let Some(h) = self.daemon.take() {
            let _ = self.rt.block_on(h);
        }
    }
}

fn fake_rtk(dir: &Path, stdout: &str) -> String {
    let path = dir.join("fake-rtk");
    std::fs::write(
        &path,
        format!("#!/bin/sh\ncat >/dev/null\nprintf '%s' '{stdout}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

fn pre(cmd: &str, agent: Option<&str>, tool_use: &str) -> String {
    let mut v = serde_json::json!({
        "session_id": "sess-1",
        "cwd": env!("CARGO_MANIFEST_DIR"),
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_use_id": tool_use,
        "tool_input": {"command": cmd, "description": "d"},
    });
    if let Some(a) = agent {
        v["agent_id"] = a.into();
        v["agent_type"] = "Explore".into();
    }
    v.to_string()
}

fn post(cmd: &str, agent: Option<&str>, tool_use: &str, stdout: &str) -> String {
    let mut v = serde_json::json!({
        "session_id": "sess-1",
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_use_id": tool_use,
        "tool_input": {"command": cmd},
        "tool_response": {"stdout": stdout, "stderr": "", "interrupted": false, "isImage": false},
    });
    if let Some(a) = agent {
        v["agent_id"] = a.into();
    }
    v.to_string()
}

#[test]
fn codex_uses_its_own_adapter_and_accounts_only_for_valid_rewrites() {
    let tmp = tempfile::tempdir().unwrap();
    let binary = fake_rtk(tmp.path(), "");
    std::fs::write(
        &binary,
        r#"#!/bin/sh
cat >/dev/null
[ "$1 $2" = "hook codex" ] || exit 9
cat "$(dirname "$0")/response"
"#,
    )
    .unwrap();
    let h = Harness::new(&binary);
    for (id, decision) in [
        ("open", None),
        ("allowed", Some("allow")),
        ("denied", Some("deny")),
        ("prompt", Some("ask")),
    ] {
        let mut hook = serde_json::json!({"hookEventName":"PreToolUse","updatedInput":{"command":"rtk git status"},"additionalContext":"keep"});
        if let Some(d) = decision {
            hook["permissionDecision"] = d.into();
        }
        std::fs::write(
            tmp.path().join("response"),
            serde_json::json!({"hookSpecificOutput":hook}).to_string(),
        )
        .unwrap();
        let mut input: serde_json::Value =
            serde_json::from_str(&pre("git status", Some("sub"), id)).unwrap();
        input["permission_mode"] = "bypassPermissions".into();
        let out = h.hook_for("codex", &input.to_string());
        assert!(out.status.success());
        let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let result = &value["hookSpecificOutput"];
        assert_eq!(result["additionalContext"], "keep");
        let allowed = decision == Some("allow");
        assert_eq!(result.get("updatedInput").is_some(), allowed);
        if allowed {
            assert_eq!(result["permissionDecision"], "allow");
            assert!(result["updatedInput"]["command"]
                .as_str()
                .unwrap()
                .ends_with("rtk git status"));
        } else if decision.is_some() {
            assert_eq!(result["permissionDecision"], "deny");
        } else {
            assert!(result.get("permissionDecision").is_none());
        }
        let row = h.store().ledger_row("sess-1", id).unwrap().unwrap();
        assert_eq!(row.rtk_rewritten, allowed);
        assert_eq!(
            row.final_cmd.as_deref(),
            Some(if allowed {
                "rtk git status"
            } else {
                "git status"
            })
        );
    }
}

#[test]
fn passthrough_and_ledger_with_fake_rtk() {
    let tmp = tempfile::tempdir().unwrap();
    let rtk_out = r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","updatedInput":{"command":"rtk git status","description":"d"}}}"#;
    let h = Harness::new(&fake_rtk(tmp.path(), rtk_out));

    let out = h.hook(&pre("git status", Some("sub-1"), "t1"));
    assert!(out.status.success());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), rtk_out);

    let out = h.hook(&post("rtk git status", Some("sub-1"), "t1", "clean"));
    assert!(out.status.success());
    assert!(out.stdout.is_empty(), "PostToolUse must print nothing");

    let row = h.store().ledger_row("sess-1", "t1").unwrap().unwrap();
    assert_eq!(row.agent, "sub-1");
    assert_eq!(row.original_cmd.as_deref(), Some("git status"));
    assert_eq!(row.final_cmd.as_deref(), Some("rtk git status"));
    assert_eq!(row.output_bytes, Some(5));
    assert!(row.rtk_rewritten);

    // Main-agent call (no agent_id) is attributed to "main".
    h.hook(&pre("ls", None, "t2"));
    assert_eq!(
        h.store().ledger_row("sess-1", "t2").unwrap().unwrap().agent,
        "main"
    );
}

#[test]
fn no_daemon_still_passes_through() {
    let tmp = tempfile::tempdir().unwrap();
    let rtk_out = r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","updatedInput":{"command":"rtk ls"}}}"#;
    let home = tmp.path().join("rma");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        format!(
            "[daemon]\nautostart = false\n[rtk]\nbinary = \"{}\"\n[cache]\nenabled = false\n",
            fake_rtk(tmp.path(), rtk_out)
        ),
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rma"))
        .args(["hook", "claude"])
        .env("RMA_HOME", &home)
        .env("RMA_CONFIG", home.join("config.toml"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(pre("ls", None, "t").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), rtk_out);
}

/// Byte-for-byte equality with calling the real rtk directly. Skipped if rtk is absent.
#[test]
fn real_rtk_output_is_forwarded_unchanged() {
    let Ok(v) = Command::new("rtk").arg("--version").output() else {
        eprintln!("SKIP real_rtk_output_is_forwarded_unchanged: `rtk` not installed");
        return;
    };
    eprintln!("using {}", String::from_utf8_lossy(&v.stdout).trim());
    let h = Harness::new("rtk");
    let payload = pre("git status", None, "t-real");

    let mut direct = Command::new("rtk")
        .args(["hook", "claude"])
        .env("RTK_DB_PATH", h.dir.path().join("rtk-direct.db"))
        // Same isolation as `Harness::hook`: the user's allow rules would add a decision.
        .env("CLAUDE_CONFIG_DIR", h.dir.path().join("claude-config"))
        .env_remove("CLAUDE_PROJECT_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    direct
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    let direct = direct.wait_with_output().unwrap();

    let ours = h.hook(&payload);
    assert_eq!(ours.status.code(), direct.status.code());
    assert_eq!(
        String::from_utf8_lossy(&ours.stdout),
        String::from_utf8_lossy(&direct.stdout)
    );
    let row = h.store().ledger_row("sess-1", "t-real").unwrap().unwrap();
    assert_eq!(row.original_cmd.as_deref(), Some("git status"));
    if !direct.stdout.is_empty() {
        assert_eq!(row.final_cmd.as_deref(), Some("rtk git status"));
        assert!(row.rtk_rewritten);
    }
}

// ---------------------------------------------------------------- M2: shared cache

const RMA: &str = env!("CARGO_BIN_EXE_rma");

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "git {args:?}");
}

/// A git repo with enough files that `ls` output is above the pointer threshold.
fn repo(parent: &Path) -> PathBuf {
    let r = parent.join("repo");
    std::fs::create_dir(&r).unwrap();
    git(&r, &["init", "-q"]);
    for i in 0..40 {
        std::fs::write(r.join(format!("file_with_a_longish_name_{i:02}.txt")), "x").unwrap();
    }
    r
}

fn exec_line(agent: &str, tool_use: &str, cmd: &str) -> String {
    format!("{RMA} exec --session sess-1 --agent {agent} --tool-use {tool_use} -- {cmd}")
}

fn text(o: &std::process::Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn exec_miss_then_cross_agent_hit_then_pointer_then_invalidation() {
    let tmp = tempfile::tempdir().unwrap();
    let r = repo(tmp.path());
    let h = Harness::with_config("/nonexistent", "");

    let first = h.sh(&exec_line("a", "t1", "ls"), &r, None);
    assert!(first.status.success());
    let body = text(&first);
    assert!(body.contains("file_with_a_longish_name_00.txt"));
    assert!(!body.contains("[rma"), "a miss prints the plain output");

    let second = h.sh(&exec_line("b", "t2", "ls"), &r, None);
    let out = text(&second);
    assert!(out.starts_with("[rma cache hit: agent a, "), "{out}");
    assert!(out.ends_with(&body), "hit = header + identical output");

    let third = h.sh(&exec_line("a", "t3", "ls"), &r, None);
    assert!(text(&third).contains("output unchanged since your identical run"));
    assert!(!text(&third).contains("file_with"));
    let fourth = h.sh(&exec_line("a", "t4", "ls"), &r, None);
    assert!(
        text(&fourth).ends_with(&body),
        "asking again returns the full output"
    );

    // A new file changes the listing: never served stale.
    std::fs::write(r.join("new.txt"), "y").unwrap();
    let fifth = h.sh(&exec_line("b", "t5", "ls"), &r, None);
    assert!(!text(&fifth).contains("[rma"));
    assert!(text(&fifth).contains("new.txt"));
}

#[test]
fn exec_failing_command_is_not_cached_and_exit_code_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let r = repo(tmp.path());
    let h = Harness::with_config("/nonexistent", "");
    for (agent, t) in [("a", "t1"), ("b", "t2")] {
        let o = h.sh(&exec_line(agent, t, "cat missing.txt"), &r, None);
        assert_eq!(o.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&o.stderr).contains("missing.txt"));
        assert!(!text(&o).contains("[rma"));
    }
    let o = h.sh(&exec_line("a", "t3", "no-such-cmd-xyz"), &r, None);
    assert_eq!(o.status.code(), Some(127));
}

#[test]
fn exec_without_daemon_runs_the_command() {
    let tmp = tempfile::tempdir().unwrap();
    let r = repo(tmp.path());
    let home = tmp.path().join("rma");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), "[daemon]\nautostart = false\n").unwrap();
    let o = Command::new("sh")
        .args(["-c", &exec_line("a", "t", "ls")])
        .current_dir(&r)
        .env("RMA_HOME", &home)
        .env("RMA_CONFIG", home.join("config.toml"))
        .output()
        .unwrap();
    assert!(o.status.success());
    assert!(text(&o).contains("file_with_a_longish_name_00.txt"));
}

/// Two agents start the same slow command at once: it runs once, the other waits and
/// gets the result with a header.
#[test]
fn exec_in_flight_dedup() {
    let tmp = tempfile::tempdir().unwrap();
    let r = repo(tmp.path());
    let bin = tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let counter = tmp.path().join("runs");
    // Fake `rtk`: count runs (outside the repo), sleep, then run the real command.
    std::fs::write(
        bin.join("rtk"),
        format!(
            "#!/bin/sh\necho run >> '{}'\nsleep 1\nexec \"$@\"\n",
            counter.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(bin.join("rtk"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let h = Harness::with_config("/nonexistent", "");

    let outs = std::thread::scope(|s| {
        let a = s.spawn(|| h.sh(&exec_line("a", "t1", "rtk ls"), &r, Some(&bin)));
        std::thread::sleep(Duration::from_millis(300));
        let b = s.spawn(|| h.sh(&exec_line("b", "t2", "rtk ls"), &r, Some(&bin)));
        [a.join().unwrap(), b.join().unwrap()]
    });
    let runs = std::fs::read_to_string(&counter).unwrap();
    assert_eq!(runs.lines().count(), 1, "command ran once");
    let b = text(&outs[1]);
    assert!(
        b.starts_with("[rma cache hit: agent a, run in progress]"),
        "{b}"
    );
    assert!(b.ends_with(&text(&outs[0])));
}

/// Full path with the real rtk: hook wraps, the wrapped line runs in a shell, a second
/// agent gets the same bytes plus a header.
#[test]
fn real_rtk_wrapped_command_end_to_end() {
    if Command::new("rtk").arg("--version").output().is_err() {
        eprintln!("SKIP real_rtk_wrapped_command_end_to_end: `rtk` not installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let r = repo(tmp.path());
    git(&r, &["add", "."]);
    let h = Harness::with_config("rtk", "");
    let mut payload: serde_json::Value =
        serde_json::from_str(&pre("git status", None, "t1")).unwrap();
    payload["cwd"] = r.display().to_string().into();
    // No allow rules in this environment: RTK leaves the decision unset, so wrapping
    // happens only with permissions bypassed.
    payload["permission_mode"] = "bypassPermissions".into();
    let hook = h.hook(&payload.to_string());
    let v: serde_json::Value = serde_json::from_slice(&hook.stdout).unwrap();
    let cmd = v["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .unwrap();
    assert!(
        cmd.contains(" exec --session sess-1 --agent main --tool-use t1 -- rtk git status"),
        "{cmd}"
    );

    let direct = h.sh("rtk git status", &r, None);
    let first = h.sh(cmd, &r, None);
    assert_eq!(
        text(&first),
        text(&direct),
        "a miss is exactly rtk's output"
    );
    let second = h.sh(&cmd.replace("--agent main", "--agent sub2"), &r, None);
    assert!(text(&second).starts_with("[rma cache hit: main agent, "));
    assert!(text(&second).ends_with(&text(&direct)));
}

// ---------------------------------------------------------------- M3

fn post_in(cwd: &Path, cmd: &str, agent: &str, tool_use: &str, stdout: &str) -> String {
    let mut v: serde_json::Value =
        serde_json::from_str(&post(cmd, Some(agent), tool_use, stdout)).unwrap();
    v["cwd"] = cwd.display().to_string().into();
    v.to_string()
}

#[test]
fn budgets_end_to_end_soft_notice_then_hard_deny() {
    let tmp = tempfile::tempdir().unwrap();
    let r = repo(tmp.path());
    let h = Harness::with_config(
        "/nonexistent",
        "[budgets]\nper_agent_soft = 10\nper_agent_hard = 30\n",
    );
    // 48 bytes = 12 tokens: crosses soft, notice once.
    let out = h.hook(&post_in(&r, "cargo build", "sub", "t1", &"x".repeat(48)));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .contains("soft limit ~10"));
    let out = h.hook(&post_in(&r, "cargo build", "sub", "t2", "y"));
    assert!(out.stdout.is_empty(), "soft notice is given once");
    // Main agent is exempt from per-agent limits.
    let mut main_pre: serde_json::Value =
        serde_json::from_str(&pre("cargo build", None, "m1")).unwrap();
    main_pre["cwd"] = r.display().to_string().into();
    h.hook(&post_in(&r, "cargo build", "sub", "t3", &"z".repeat(200)));
    let out = h.hook(&main_pre.to_string());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("deny"));
    // The subagent is over hard: next Bash is denied.
    let mut sub_pre: serde_json::Value =
        serde_json::from_str(&pre("cargo build", Some("sub"), "t4")).unwrap();
    sub_pre["cwd"] = r.display().to_string().into();
    let out = h.hook(&sub_pre.to_string());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");
}

/// Correlation against rows written by the real rtk (format, cwd, timing).
#[test]
fn real_rtk_history_correlation() {
    if Command::new("rtk").arg("--version").output().is_err() {
        eprintln!("SKIP real_rtk_history_correlation: `rtk` not installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let r = repo(tmp.path());
    let h = Harness::new("rtk");
    let mut p: serde_json::Value =
        serde_json::from_str(&pre("git status", Some("sub"), "t1")).unwrap();
    p["cwd"] = r.display().to_string().into();
    h.hook(&p.to_string());
    let ran = h.sh("rtk git status", &r, None);
    h.hook(&post_in(&r, "rtk git status", "sub", "t1", &text(&ran)));

    let rtk_db = h.dir.path().join("rtk-history.db");
    assert!(rtk_db.is_file(), "rtk wrote its history to RTK_DB_PATH");
    let store = h.store();
    let later = rma_core::protocol::now_ms() + 60_000;
    assert_eq!(store.reconcile_rtk(&rtk_db, later).unwrap(), 1);
    let g = store.gain(&Default::default()).unwrap();
    let sub = g.iter().find(|a| a.agent == "sub").unwrap();
    assert_eq!(sub.rtk_matched_calls, 1, "{g:?}");
    assert!(sub.rtk_input_tokens > 0);
}

// ---------------------------------------------------------------- M4: MCP server

fn mcp(
    h: &Harness,
    project: &Path,
    path_prefix: Option<&Path>,
    msgs: &[serde_json::Value],
) -> Vec<serde_json::Value> {
    let mut path = std::env::var("PATH").unwrap_or_default();
    if let Some(p) = path_prefix {
        path = format!("{}:{path}", p.display());
    }
    let mut child = Command::new(RMA)
        .arg("mcp")
        .current_dir(project)
        .env("PATH", path)
        .env("RMA_HOME", h.home())
        .env("RMA_CONFIG", h.home().join("config.toml"))
        .env_remove("CLAUDE_PROJECT_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for m in msgs {
        writeln!(stdin, "{m}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn call(id: u64, name: &str, args: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}})
}

fn tool_text(v: &serde_json::Value) -> &str {
    v["result"]["content"][0]["text"].as_str().unwrap()
}

#[test]
fn mcp_board_shared_between_calls_and_secrets_redacted() {
    let tmp = tempfile::tempdir().unwrap();
    let r = repo(tmp.path());
    let h = Harness::with_config("/nonexistent", "");
    let out = mcp(
        &h,
        &r,
        None,
        &[
            serde_json::json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            call(
                1,
                "rma_board_post",
                serde_json::json!({"topic": "bug", "text": "parser.rs:42 panics; key AKIAIOSFODNN7EXAMPLE"}),
            ),
        ],
    );
    assert_eq!(out.len(), 2, "notification gets no reply");
    assert!(tool_text(&out[1]).contains("1 secret-like value(s) redacted"));
    // A second MCP session (another agent) sees it.
    let out = mcp(
        &h,
        &r,
        None,
        &[call(
            2,
            "rma_board_query",
            serde_json::json!({"topic": "bug"}),
        )],
    );
    let t = tool_text(&out[0]);
    assert!(
        t.contains("parser.rs:42 panics") && t.contains("[REDACTED]") && !t.contains("AKIA"),
        "{t}"
    );
}

#[test]
fn mcp_bulk_read_is_cached_until_a_file_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let r = repo(tmp.path());
    let bin = tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let counter = tmp.path().join("runs");
    // Fake `rtk bulk-read`: count runs, answer with the question and file contents.
    std::fs::write(
        bin.join("rtk"),
        format!(
            "#!/bin/sh\necho run >> '{}'\nshift; shift; q=\"$1\"; shift\necho \"answer to $q:\"; cat \"$@\"\n",
            counter.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(bin.join("rtk"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(r.join("notes.md"), "v1\n").unwrap();
    let h = Harness::with_config("/nonexistent", "[rtk]\n");
    // [rtk] binary defaults to "rtk" on PATH (the harness's own rtk setting is overridden below).
    std::fs::write(
        h.home().join("config.toml"),
        "[daemon]\nautostart = false\n",
    )
    .unwrap();
    let args = serde_json::json!({"question": "what version?", "paths": ["notes.md"]});
    let first = mcp(
        &h,
        &r,
        Some(&bin),
        &[call(1, "rma_bulk_read", args.clone())],
    );
    assert!(tool_text(&first[0]).starts_with("answer to what version?:\nv1"));
    let second = mcp(
        &h,
        &r,
        Some(&bin),
        &[call(2, "rma_bulk_read", args.clone())],
    );
    assert!(tool_text(&second[0]).starts_with("[rma cache hit: same bulk-read answer"));
    assert!(tool_text(&second[0]).ends_with("v1\n"));
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        1
    );
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(r.join("notes.md"), "v2 changed\n").unwrap();
    let third = mcp(&h, &r, Some(&bin), &[call(3, "rma_bulk_read", args)]);
    assert!(
        tool_text(&third[0]).contains("v2 changed"),
        "file changed: re-run"
    );
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        2
    );
}

fn piped_line(agent: &str, tool_use: &str, cmd: &str) -> String {
    format!("{RMA} exec --session sess-1 --agent {agent} --tool-use {tool_use} --piped -- {cmd}")
}

#[test]
fn chain_segments_hit_and_pipe_consumers_see_identical_input() {
    let tmp = tempfile::tempdir().unwrap();
    let r = repo(tmp.path());
    let h = Harness::with_config("/nonexistent", "");
    let line = |agent: &str, t: &str| {
        format!(
            "{} && {} | head -3 && {} | wc -l",
            exec_line(agent, t, "git status --short"),
            piped_line(agent, t, "ls"),
            piped_line(agent, t, "ls"),
        )
    };
    let plain = h.sh("git status --short && ls | head -3 && ls | wc -l", &r, None);
    let first = h.sh(&line("a", "t1"), &r, None);
    assert!(first.status.success());
    assert_eq!(text(&first), text(&plain), "a miss is byte-identical");

    // Same agent again: piped segments never become pointers, and their hit header goes
    // to stderr, so `head` and `wc -l` see exactly the real output.
    let again = h.sh(&line("a", "t2"), &r, None);
    let err = String::from_utf8_lossy(&again.stderr);
    assert!(err.contains("[rma cache hit"), "never silent: {err}");
    let out = text(&again);
    let piped_part = text(&h.sh("ls | head -3 && ls | wc -l", &r, None));
    assert!(out.ends_with(&piped_part), "{out}");
    // The unpiped segment is a same-agent repeat: a pointer is fine there.
    assert!(out.starts_with("[rma: output unchanged"), "{out}");
}

#[test]
fn closed_pipe_kills_the_producer_and_nothing_is_stored() {
    let tmp = tempfile::tempdir().unwrap();
    let r = repo(tmp.path());
    // 40 files, but `head -1` closes the pipe after the first line. With a pipe buffer
    // bigger than the output the producer may finish anyway; either way the result must
    // be what `head -1` prints, and the shell must exit 0.
    let h = Harness::with_config("/nonexistent", "");
    let o = h.sh(
        &format!("{} | head -1", piped_line("a", "t1", "ls")),
        &r,
        None,
    );
    assert!(o.status.success());
    assert_eq!(text(&o), "file_with_a_longish_name_00.txt\n");
    let o = h.sh(
        &format!("{} | head -1", piped_line("b", "t2", "ls")),
        &r,
        None,
    );
    assert_eq!(text(&o), "file_with_a_longish_name_00.txt\n");

    // Output far beyond the pipe buffer: the consumer leaves early, the producer gets
    // SIGPIPE, and the partial run is not stored (the next run is not a hit).
    let big: String = (0..400_000).map(|i| format!("line {i}\n")).collect();
    std::fs::write(r.join("big.txt"), big).unwrap();
    for (agent, t) in [("a", "t3"), ("b", "t4")] {
        let o = h.sh(
            &format!("{} | head -1", piped_line(agent, t, "cat big.txt")),
            &r,
            None,
        );
        assert_eq!(text(&o), "line 0\n");
        assert!(!String::from_utf8_lossy(&o.stderr).contains("[rma cache hit"));
    }
}

fn exec_in(session: &str, agent: &str, tool_use: &str, cmd: &str) -> String {
    format!("{RMA} exec --session {session} --agent {agent} --tool-use {tool_use} -- {cmd}")
}

fn bash_event(event: &str, session: &str, cwd: &Path, cmd: &str, tool_use: &str) -> String {
    serde_json::json!({
        "session_id": session,
        "cwd": cwd,
        "hook_event_name": event,
        "tool_name": "Bash",
        "tool_use_id": tool_use,
        "tool_input": {"command": cmd},
        "tool_response": {"stdout": "", "stderr": "", "interrupted": false, "isImage": false},
    })
    .to_string()
}

#[test]
fn a_write_in_any_session_invalidates_every_session() {
    let tmp = tempfile::tempdir().unwrap();
    let r = repo(tmp.path());
    let bin = tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    // RTK prints nothing (no rewrite): the hook only tracks the writer.
    let h = Harness::with_config(&fake_rtk(&bin, ""), "");
    let hit = |o: &std::process::Output| text(o).starts_with("[rma cache hit");

    assert!(!hit(&h.sh(&exec_in("s1", "main", "t1", "ls"), &r, None)));
    assert!(
        hit(&h.sh(&exec_in("s3", "main", "t2", "ls"), &r, None)),
        "independent sessions share by default (scope = repo)"
    );

    // Session 2 starts a command that may write (its effect on `ls` is invisible to the
    // key, e.g. a build writing ignored files): nobody is served while it runs...
    let o = h.hook(&bash_event("PreToolUse", "s2", &r, "make build", "w1"));
    assert!(o.status.success());
    assert!(!hit(&h.sh(&exec_in("s3", "main", "t3", "ls"), &r, None)));
    assert!(!hit(&h.sh(&exec_in("s1", "main", "t4", "ls"), &r, None)));
    // ...nor from entries made before it ended.
    h.hook(&bash_event("PostToolUse", "s2", &r, "make build", "w1"));
    assert!(!hit(&h.sh(&exec_in("s1", "main", "t5", "ls"), &r, None)));
    assert!(
        hit(&h.sh(&exec_in("s4", "main", "t6", "ls"), &r, None)),
        "a fresh entry after the write is shared again"
    );
}

#[test]
fn content_mode_shares_between_worktrees_and_a_write_invalidates() {
    let tmp = tempfile::tempdir().unwrap();
    let a = repo(tmp.path());
    git(&a, &["add", "."]);
    git(
        &a,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "init",
        ],
    );
    let b = tmp.path().join("wt");
    git(
        &a,
        &["worktree", "add", "-q", "--detach", b.to_str().unwrap()],
    );
    git(&a, &["checkout", "-q", "--detach"]);
    let bin = tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let h = Harness::with_config(&fake_rtk(&bin, ""), "[cache]\nkey_mode = \"content\"\n");
    let hit = |o: &std::process::Output| text(o).starts_with("[rma cache hit");
    let cat = "cat file_with_a_longish_name_01.txt";

    let first = h.sh(&exec_in("s1", "main", "t1", cat), &a, None);
    assert!(!hit(&first));
    let other = h.sh(&exec_in("s2", "main", "t2", cat), &b, None);
    assert!(hit(&other), "identical worktree, other session: shared");
    assert!(text(&other).ends_with(&text(&first)));
    // `ls` stays path-keyed even in content mode.
    h.sh(&exec_in("s1", "main", "t3", "ls"), &a, None);
    assert!(!hit(&h.sh(&exec_in("s2", "main", "t4", "ls"), &b, None)));

    // A write in worktree a (invisible to the key) invalidates a's entries for b too.
    h.hook(&bash_event("PreToolUse", "s1", &a, "make", "w1"));
    h.hook(&bash_event("PostToolUse", "s1", &a, "make", "w1"));
    assert!(!hit(&h.sh(&exec_in("s2", "main", "t5", cat), &b, None)));
}

#[test]
fn dependency_reads_are_shared_between_sessions_in_different_repos() {
    let tmp = tempfile::tempdir().unwrap();
    let a = repo(&tmp.path().join("a").tap_mkdir());
    let b = repo(&tmp.path().join("b").tap_mkdir());
    let store = tmp.path().join("store/idx/somecrate-1.0.0/src");
    std::fs::create_dir_all(&store).unwrap();
    let body: String = (0..50).map(|i| format!("pub fn f{i}() {{}}\n")).collect();
    std::fs::write(store.join("lib.rs"), &body).unwrap();
    let h = Harness::with_config(
        "/nonexistent",
        &format!(
            "[deps]\nstores = [\"{}\"]\n",
            tmp.path().join("store").display()
        ),
    );
    let hit = |o: &std::process::Output| text(o).starts_with("[rma cache hit");
    let cat = format!("cat {}", store.join("lib.rs").display());

    let first = h.sh(&exec_in("s1", "main", "t1", &cat), &a, None);
    assert!(!hit(&first));
    assert_eq!(text(&first), body);
    let other = h.sh(&exec_in("s2", "main", "t2", &cat), &b, None);
    assert!(hit(&other), "another session in another repo: shared");
    assert!(text(&other).ends_with(&body));

    // A write in repo a doesn't touch dependency entries; a change to the file does.
    h.hook(&bash_event("PreToolUse", "s1", &a, "make", "w1"));
    h.hook(&bash_event("PostToolUse", "s1", &a, "make", "w1"));
    assert!(hit(&h.sh(&exec_in("s3", "main", "t3", &cat), &b, None)));
    std::fs::write(store.join("lib.rs"), "changed\n").unwrap();
    let after = h.sh(&exec_in("s3", "main", "t4", &cat), &b, None);
    assert!(!hit(&after));
    assert_eq!(text(&after), "changed\n");
}

trait TapMkdir {
    fn tap_mkdir(self) -> Self;
}

impl TapMkdir for PathBuf {
    fn tap_mkdir(self) -> Self {
        std::fs::create_dir_all(&self).unwrap();
        self
    }
}

#[test]
fn external_queries_are_shared_across_repos_with_the_same_remote() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin").tap_mkdir();
    let gh = bin.join("gh");
    // A fake gh that prints a "PR list" and counts its runs.
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\necho run >> {}\nprintf '#1 fix things\\n#2 add stuff\\n'\n",
            tmp.path().join("runs").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mk = |name: &str, remote: &str| {
        let r = repo(&tmp.path().join(name).tap_mkdir());
        git(&r, &["remote", "add", "origin", remote]);
        r
    };
    let a = mk("a", "https://github.com/o/r.git");
    let b = mk("b", "https://github.com/o/r.git");
    let c = mk("c", "https://github.com/o/other.git");
    let h = Harness::with_config("/nonexistent", "[cache]\nexternal = [\"gh pr list\"]\n");
    let hit = |o: &std::process::Output| text(o).starts_with("[rma cache hit");
    let run =
        |s: &str, t: &str, dir: &Path| h.sh(&exec_in(s, "main", t, "gh pr list"), dir, Some(&bin));

    assert!(!hit(&run("s1", "t1", &a)));
    assert!(
        hit(&run("s2", "t2", &b)),
        "same GitHub repo from another clone: shared"
    );
    assert!(!hit(&run("s3", "t3", &c)), "another GitHub repo");
    let runs = std::fs::read_to_string(tmp.path().join("runs")).unwrap();
    assert_eq!(runs.lines().count(), 2);
}

/// A fake test runner on PATH that counts its real runs in a file outside the repo.
fn fake_runner(bin: &Path, name: &str, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(bin).unwrap();
    let p = bin.join(name);
    std::fs::write(&p, format!("#!/bin/sh\necho run >> \"$COUNT\"\n{script}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn test_runners_passing_runs_shared_failures_and_writers_rerun() {
    let tmp = tempfile::tempdir().unwrap();
    let r = repo(tmp.path());
    let bin = tmp.path().join("bin");
    let count = tmp.path().join("count");
    fake_runner(&bin, "pytest", "echo '3 passed in 0.01s'");
    fake_runner(&bin, "jest", "echo 'FAIL a.test.js'; exit 1");
    fake_runner(&bin, "mypy", "echo x >> generated.txt; echo 'Success'");
    let h = Harness::with_config("/nonexistent", "");
    let runs = || {
        std::fs::read_to_string(&count)
            .unwrap_or_default()
            .lines()
            .count()
    };
    let line = |agent: &str, t: &str, cmd: &str| {
        format!(
            "PATH={}:$PATH COUNT={} {}",
            bin.display(),
            count.display(),
            exec_line(agent, t, cmd)
        )
    };

    let a = h.sh(&line("a", "t1", "pytest -q"), &r, None);
    assert!(text(&a).contains("3 passed"));
    let b = h.sh(&line("b", "t2", "pytest -q"), &r, None);
    assert!(text(&b).starts_with("[rma cache hit:"), "{}", text(&b));
    assert!(text(&b).contains("3 passed"));
    assert_eq!(runs(), 1, "a passing run is shared");

    for (ag, t) in [("a", "t3"), ("b", "t4")] {
        let o = h.sh(&line(ag, t, "jest"), &r, None);
        assert_eq!(o.status.code(), Some(1));
        assert!(!text(&o).contains("[rma"));
    }
    assert_eq!(runs(), 3, "failing runs are never served from the cache");

    for (ag, t) in [("a", "t5"), ("b", "t6")] {
        let o = h.sh(&line(ag, t, "mypy src"), &r, None);
        assert!(!text(&o).contains("[rma"), "{}", text(&o));
    }
    assert_eq!(
        runs(),
        5,
        "a run that changes the working tree is not stored"
    );
}

#[test]
fn commands_rtk_does_not_rewrite_are_wrapped_only_when_settings_allow_them() {
    let tmp = tempfile::tempdir().unwrap();
    let r = repo(tmp.path());
    let fake = fake_rtk(tmp.path(), ""); // RTK: no rewrite, no decision
    let h = Harness::with_config(&fake, "");
    let payload = |cmd: &str, t: &str| {
        let mut v: serde_json::Value = serde_json::from_str(&pre(cmd, None, t)).unwrap();
        v["cwd"] = r.display().to_string().into();
        v.to_string()
    };
    // No settings: left to Claude Code, untouched.
    let o = h.hook(&payload("wc -l file_with_a_longish_name_00.txt", "t1"));
    assert!(
        o.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&o.stdout)
    );

    std::fs::create_dir_all(r.join(".claude")).unwrap();
    std::fs::write(
        r.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Bash(wc:*)","Bash(sed:*)"],"deny":["Bash(sed -i:*)"]}}"#,
    )
    .unwrap();
    let o = h.hook(&payload("wc -l file_with_a_longish_name_00.txt", "t2"));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let hso = &v["hookSpecificOutput"];
    assert_eq!(hso["permissionDecision"], "allow");
    assert_eq!(
        hso["updatedInput"]["description"], "d",
        "other input fields kept"
    );
    let cmd = hso["updatedInput"]["command"].as_str().unwrap();
    assert!(
        cmd.contains(" exec --session sess-1 --agent main --tool-use t2 -- wc -l"),
        "{cmd}"
    );
    let first = h.sh(cmd, &r, None);
    assert!(text(&first).contains("file_with_a_longish_name_00.txt"));
    let second = h.sh(&cmd.replace("--agent main", "--agent b"), &r, None);
    assert!(text(&second).starts_with("[rma cache hit:"));

    // A deny rule naming the program, or a path outside the project: not ours to allow.
    let o = h.hook(&payload(
        "sed -n 1,2p file_with_a_longish_name_00.txt",
        "t3",
    ));
    assert!(o.stdout.is_empty());
    let o = h.hook(&payload("wc -l /etc/hostname", "t4"));
    assert!(o.stdout.is_empty());
}

/// Regression (benchmark): a finished wrapped *chain* must not count as a write. Its
/// PostToolUse used to bump the repo epoch, so no other agent ever got a hit.
#[test]
fn finished_wrapped_chain_keeps_the_cache_for_other_agents() {
    let tmp = tempfile::tempdir().unwrap();
    let r = repo(tmp.path());
    let fake = fake_rtk(tmp.path(), "");
    let h = Harness::with_config(&fake, "");
    std::fs::create_dir_all(r.join(".claude")).unwrap();
    std::fs::write(
        r.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Bash(git:*)","Bash(wc:*)","Bash(echo:*)"]}}"#,
    )
    .unwrap();
    let line = "git status && echo --- && wc -l file_with_a_longish_name_00.txt";
    let run = |agent: &str, t: &str| {
        let mut v: serde_json::Value = serde_json::from_str(&pre(line, Some(agent), t)).unwrap();
        v["cwd"] = r.display().to_string().into();
        let o = h.hook(&v.to_string());
        let v2: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        let cmd = v2["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .unwrap()
            .to_string();
        let out = h.sh(&cmd, &r, None);
        let mut post: serde_json::Value =
            serde_json::from_str(&post(&cmd, Some(agent), t, &text(&out))).unwrap();
        post["cwd"] = r.display().to_string().into();
        h.hook(&post.to_string());
        text(&out)
    };
    let first = run("a", "t1");
    assert!(!first.contains("[rma cache hit"), "{first}");
    let second = run("b", "t2");
    assert!(second.contains("[rma cache hit"), "{second}");
}

/// `git ls-files` straight to the agent is grouped by directory (lossless); piped into
/// another command it stays byte for byte what git printed.
#[test]
fn ls_files_is_compacted_for_the_agent_but_not_for_a_pipe() {
    let tmp = tempfile::tempdir().unwrap();
    let r = repo(tmp.path());
    for d in ["crates/core/src", "crates/daemon/src"] {
        std::fs::create_dir_all(r.join(d)).unwrap();
        for i in 0..8 {
            std::fs::write(r.join(format!("{d}/module_number_{i}.rs")), "x").unwrap();
        }
    }
    git(&r, &["add", "."]);
    let raw = Command::new("git")
        .args(["ls-files"])
        .current_dir(&r)
        .output()
        .unwrap()
        .stdout;
    let h = Harness::with_config("/nonexistent", "");

    let first = text(&h.sh(&exec_line("a", "t1", "git ls-files"), &r, None));
    assert!(
        first.starts_with("[rma: the 56 paths of git ls-files, grouped by directory]\n"),
        "{first}"
    );
    assert!(first.contains("\ncrates/core/src/: module_number_0.rs module_number_1.rs"));
    assert!(first.len() < raw.len());

    let second = text(&h.sh(&exec_line("b", "t2", "git ls-files"), &r, None));
    assert!(second.starts_with("[rma cache hit: agent a, "), "{second}");
    assert!(second.contains("\n[rma: the 56 paths of git ls-files"));

    let piped = h.sh(
        &format!(
            "{RMA} exec --session sess-1 --agent c --tool-use t3 --piped -- git ls-files | cat"
        ),
        &r,
        None,
    );
    assert_eq!(piped.stdout, raw, "a consumer sees git's own output");
}
