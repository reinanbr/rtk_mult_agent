use super::*;
use rma_core::protocol::Response;
use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt;

#[derive(Default)]
struct Recorder {
    ops: RefCell<Vec<Op>>,
    /// Canned response for ReadCheck.
    read_dedup: bool,
    /// Canned response for BudgetCheck.
    budget: BudgetStatus,
}

impl Sink for Recorder {
    fn send(&self, op: Op) -> Option<Response> {
        let reply = match &op {
            Op::ReadCheck(_) => Response::ok(
                serde_json::to_value(ReadReply {
                    dedup: self.read_dedup,
                    since_ms: now_ms() - 5_000,
                })
                .unwrap(),
            ),
            Op::BudgetCheck(q) => {
                let mut b = self.budget.clone();
                b.newly = b.newly && q.notify;
                Response::ok(serde_json::to_value(b).unwrap())
            }
            _ => Response::ok(Value::Null),
        };
        self.ops.borrow_mut().push(op);
        Some(reply)
    }
}

/// A fake `rtk` that prints a fixed response, so unit tests don't depend on RTK.
fn fake_rtk(dir: &Path, stdout: &str, code: i32) -> String {
    let path = dir.join("rtk");
    std::fs::write(
        &path,
        format!("#!/bin/sh\ncat >/dev/null\nprintf '%s' '{stdout}'\nexit {code}\n"),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

fn cfg_with(binary: String) -> Config {
    let mut c = Config::default();
    c.rtk.binary = binary;
    c
}

/// Keep the user's own Claude settings out of the tests: `own_wrap` reads allow rules
/// from `CLAUDE_CONFIG_DIR` (or `~/.claude`), which would make results machine-dependent.
fn hermetic() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let dir: &'static tempfile::TempDir = Box::leak(Box::new(tempfile::tempdir().unwrap()));
        std::env::set_var("CLAUDE_CONFIG_DIR", dir.path());
        // Inside a Claude Code shell this names the real project; the payload's repo is it.
        std::env::remove_var("CLAUDE_PROJECT_DIR");
    });
}

fn run(stdin: &str, cfg: &Config, rec: &Recorder) -> HookOutput {
    hermetic();
    handle(
        stdin.as_bytes(),
        &Ctx {
            cfg,
            sink: rec,
            rma_bin: PathBuf::from("/opt/bin/rma"),
        },
    )
}

/// A git repo dir to use as payload cwd (wrapping requires one).
fn repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir(d.path().join(".git")).unwrap();
    std::fs::write(d.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    d
}

fn pre(cwd: &Path, cmd: &str) -> String {
    serde_json::json!({
        "session_id": "s1", "hook_event_name": "PreToolUse", "tool_name": "Bash",
        "tool_use_id": "t1", "agent_id": "sub9", "agent_type": "Explore",
        "cwd": cwd, "tool_input": {"command": cmd, "description": "d"}
    })
    .to_string()
}

fn rtk_rewrite(cmd: &str, decision: Option<&str>) -> String {
    let mut hso = serde_json::json!({
        "hookEventName": "PreToolUse",
        "permissionDecisionReason": "RTK auto-rewrite",
        "updatedInput": {"command": cmd, "description": "d"}
    });
    if let Some(d) = decision {
        hso["permissionDecision"] = d.into();
    }
    serde_json::json!({ "hookSpecificOutput": hso }).to_string()
}

fn updated_command(out: &HookOutput) -> String {
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    v["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn cacheable_rtk_rewrite_is_wrapped_and_rest_of_output_kept() {
    let dir = tempfile::tempdir().unwrap();
    let r = repo();
    let cfg = cfg_with(fake_rtk(
        dir.path(),
        &rtk_rewrite("rtk git status", Some("allow")),
        0,
    ));
    let rec = Recorder::default();
    let out = run(&pre(r.path(), "git status"), &cfg, &rec);
    let cmd = updated_command(&out);
    assert_eq!(
        cmd,
        "/opt/bin/rma exec --session s1 --agent sub9 --tool-use t1 --agent-type Explore -- rtk git status"
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "allow");
    assert_eq!(v["hookSpecificOutput"]["updatedInput"]["description"], "d");
    let ops = rec.ops.borrow();
    assert!(!ops.iter().any(|o| matches!(o, Op::WriterBegin(_))));
    let Some(Op::LedgerPre(e)) = ops.last() else {
        panic!("{ops:?}")
    };
    assert_eq!(e.cache_status, "wrapped");
    assert_eq!(e.final_cmd.as_deref(), Some("rtk git status"));
}

#[test]
fn not_wrapped_when_rtk_did_not_rewrite_or_asked_or_not_cacheable() {
    let dir = tempfile::tempdir().unwrap();
    let r = repo();
    for (rtk_out, cmd) in [
        (String::new(), "git status"), // no rewrite (e.g. deny rule)
        (rtk_rewrite("rtk git status", Some("ask")), "git status"), // ask
        (rtk_rewrite("rtk git status", None), "git status"), // left to the host
        (
            rtk_rewrite("rtk git status | head", None),
            "git status | head",
        ),
        (rtk_rewrite("rtk cargo test", None), "cargo test"),
    ] {
        let cfg = cfg_with(fake_rtk(dir.path(), &rtk_out, 0));
        let out = run(&pre(r.path(), cmd), &cfg, &Recorder::default());
        assert_eq!(out.stdout, rtk_out.as_bytes(), "{cmd}: forwarded unchanged");
    }
}

#[test]
fn undecided_rewrite_is_wrapped_only_when_permissions_are_bypassed() {
    let dir = tempfile::tempdir().unwrap();
    let r = repo();
    let cfg = cfg_with(fake_rtk(
        dir.path(),
        &rtk_rewrite("rtk git status", None),
        0,
    ));
    let mut p: Value = serde_json::from_str(&pre(r.path(), "git status")).unwrap();
    for (mode, wrapped) in [
        ("default", false),
        ("auto", false),
        ("dontAsk", false),
        ("bypassPermissions", true),
    ] {
        p["permission_mode"] = mode.into();
        let out = run(&p.to_string(), &cfg, &Recorder::default());
        if mode == "auto" {
            // No rule covers it: the rewrite is dropped (rtk-ai/rtk#4627).
            assert!(out.stdout.is_empty(), "{mode}");
            continue;
        }
        assert_eq!(updated_command(&out).contains(" exec "), wrapped, "{mode}");
    }
}

#[test]
fn read_only_chains_wrap_each_cacheable_segment() {
    let dir = tempfile::tempdir().unwrap();
    let r = repo();
    let chain = "rtk git status && git ls-files | head -100 && rtk rg -n \"a b\" . 2>/dev/null";
    let cfg = cfg_with(fake_rtk(dir.path(), &rtk_rewrite(chain, Some("allow")), 0));
    let rec = Recorder::default();
    let out = run(
        &pre(r.path(), "git status && git ls-files | head -100"),
        &cfg,
        &rec,
    );
    let x = "/opt/bin/rma exec --session s1 --agent sub9 --tool-use t1 --agent-type Explore";
    assert_eq!(
        updated_command(&out),
        format!(
            "{x} -- rtk git status && {x} --piped -- git ls-files | head -100 && {x} -- rtk rg -n \"a b\" . 2>/dev/null"
        )
    );
    let ops = rec.ops.borrow();
    assert!(!ops.iter().any(|o| matches!(o, Op::WriterBegin(_))));
}

#[test]
fn allow_sed_print_lets_rma_allow_a_chain_rtk_left_open() {
    let dir = tempfile::tempdir().unwrap();
    let r = repo();
    std::fs::create_dir(r.path().join(".claude")).unwrap();
    std::fs::write(
        r.path().join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Bash(rg *)"]}}"#,
    )
    .unwrap();
    let line = "rg -n x src && sed -n 1,5p a.rs";
    let rtk = |rewrite: &str| fake_rtk(dir.path(), &rtk_rewrite(rewrite, None), 0);
    let note = |cfg: &Config, cmd: &str| {
        let rec = Recorder::default();
        let out = run(&pre(r.path(), cmd), cfg, &rec);
        let ops = rec.ops.borrow();
        let Some(Op::LedgerPre(e)) = ops.last() else {
            panic!("{ops:?}")
        };
        (out, e.cache_status.clone(), e.note.clone())
    };

    let mut cfg = cfg_with(rtk("rtk rg -n x src && sed -n 1,5p a.rs"));
    cfg.cache.allow_sed_print = false;
    let (out, status, why) = note(&cfg, line);
    assert_eq!(
        (status.as_str(), why.as_deref()),
        ("bypass", Some("not-allowed"))
    );
    assert!(!String::from_utf8_lossy(&out.stdout).contains("\"allow\""));

    cfg.cache.allow_sed_print = true;
    let (out, status, _) = note(&cfg, line);
    assert_eq!(status, "wrapped");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "allow");
    assert!(
        updated_command(&out).contains("exec"),
        "{}",
        updated_command(&out)
    );

    // Anything but the strict print form, or a part with no rule, stays with Claude Code.
    for (rewrite, original) in [
        (
            "rtk rg -n x src && sed -n 1,5p /etc/passwd",
            "rg -n x src && sed -n 1,5p /etc/passwd",
        ),
        ("rtk rg -n x src && rtk wc -l a", "rg -n x src && wc -l a"),
    ] {
        let cfg = Config {
            cache: rma_core::config::CacheConfig {
                allow_sed_print: true,
                ..Default::default()
            },
            ..cfg_with(rtk(rewrite))
        };
        let (_, status, why) = note(&cfg, original);
        assert_eq!(
            (status.as_str(), why.as_deref()),
            ("bypass", Some("not-allowed")),
            "{original}"
        );
    }
    let mut cfg = cfg_with(rtk("rtk rg -n x src && sed -n -i 1p a.rs"));
    cfg.cache.allow_sed_print = true;
    let (_, _, why) = note(&cfg, "rg -n x src && sed -n -i 1p a.rs");
    assert_eq!(why.as_deref(), Some("writes"));
}

/// rtk-ai/rtk#4627: in auto mode, an RTK rewrite with no decision is allowed by rma when
/// its own check passes, kept when a rule covers the rewritten form, dropped otherwise.
#[test]
fn auto_mode_keeps_only_allowed_rewrites() {
    let dir = tempfile::tempdir().unwrap();
    let r = repo();
    std::fs::create_dir(r.path().join(".claude")).unwrap();
    std::fs::write(
        r.path().join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Bash(jq *)","Bash(rtk curl *)"]}}"#,
    )
    .unwrap();
    let in_mode = |cmd: &str, mode: &str| {
        let mut v: Value = serde_json::from_str(&pre(r.path(), cmd)).unwrap();
        v["permission_mode"] = mode.into();
        v.to_string()
    };
    let go = |rewrite: &str, original: &str, mode: &str, cfg_all: bool| {
        let mut cfg = cfg_with(fake_rtk(dir.path(), &rtk_rewrite(rewrite, None), 0));
        if cfg_all {
            cfg.rtk.auto_mode_rewrites = rma_core::config::AutoModeRewrites::All;
        }
        let rec = Recorder::default();
        let out = run(&in_mode(original, mode), &cfg, &rec);
        let ops = rec.ops.borrow();
        let Some(Op::LedgerPre(e)) = ops.last() else {
            panic!("{ops:?}")
        };
        (out, e.note.clone(), e.rtk_rewritten, e.final_cmd.clone())
    };
    let decision = |out: &HookOutput| -> Option<String> {
        let v: Value = serde_json::from_slice(&out.stdout).ok()?;
        v["hookSpecificOutput"]["permissionDecision"]
            .as_str()
            .map(str::to_owned)
    };

    // rma's own check passes (`jq` rule, read-only, in the project): allow RTK's rewrite.
    let (out, _, rewritten, _) = go("rtk jq . a.json", "jq . a.json", "auto", false);
    assert_eq!(decision(&out).as_deref(), Some("allow"));
    assert_eq!(updated_command(&out), "rtk jq . a.json");
    assert!(rewritten);

    // Only the rewritten form has a rule: keep it as RTK returned it.
    let (out, note, _, _) = go("rtk curl -s https://x", "curl -s https://x", "auto", false);
    assert_eq!(decision(&out), None);
    assert_eq!(updated_command(&out), "rtk curl -s https://x");
    assert_ne!(note.as_deref(), Some("auto-unrewritten"));

    // Nothing allows it: run it as Claude sent it.
    let (out, note, rewritten, final_cmd) = go(
        "rtk grep -n x src && rtk ls",
        "grep -n x src && ls",
        "auto",
        false,
    );
    assert!(
        out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(note.as_deref(), Some("auto-unrewritten"));
    assert!(!rewritten);
    assert_eq!(final_cmd.as_deref(), Some("grep -n x src && ls"));

    // Other modes, or `auto_mode_rewrites = "all"`: RTK's rewrite as before.
    for (mode, all) in [("default", false), ("acceptEdits", false), ("auto", true)] {
        let (out, note, _, _) = go(
            "rtk grep -n x src && rtk ls",
            "grep -n x src && ls",
            mode,
            all,
        );
        assert_eq!(
            updated_command(&out),
            "rtk grep -n x src && rtk ls",
            "{mode}"
        );
        assert_eq!(note.as_deref(), Some("not-allowed"), "{mode}");
    }
}

#[test]
fn ledger_records_why_a_call_was_not_wrapped() {
    let dir = tempfile::tempdir().unwrap();
    let r = repo();
    for (rewrite, decision, why) in [
        ("rtk git status && touch x", Some("allow"), "writes"),
        // A write is a write even without an allow rule: `--allow-reads` wouldn't help it.
        ("rtk git status && touch x", None, "writes"),
        ("rtk git status && echo hi", None, "not-allowed"),
        ("echo hi && pwd", Some("allow"), "not-cacheable"),
        ("rtk git status", None, "not-allowed"),
    ] {
        let cfg = cfg_with(fake_rtk(dir.path(), &rtk_rewrite(rewrite, decision), 0));
        let rec = Recorder::default();
        run(&pre(r.path(), "git status"), &cfg, &rec);
        let ops = rec.ops.borrow();
        let Some(Op::LedgerPre(e)) = ops.last() else {
            panic!("{ops:?}")
        };
        assert_eq!(e.cache_status, "bypass");
        assert_eq!(e.note.as_deref(), Some(why), "{rewrite}");
    }
}

#[test]
fn not_wrapped_outside_a_repo_or_in_background_or_when_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let rtk_out = rtk_rewrite("rtk git status", Some("allow"));
    let cfg = cfg_with(fake_rtk(dir.path(), &rtk_out, 0));
    let no_repo = tempfile::tempdir().unwrap();
    let out = run(
        &pre(no_repo.path(), "git status"),
        &cfg,
        &Recorder::default(),
    );
    assert_eq!(out.stdout, rtk_out.as_bytes());

    let r = repo();
    let mut p: Value = serde_json::from_str(&pre(r.path(), "git status")).unwrap();
    p["tool_input"]["run_in_background"] = true.into();
    let out = run(&p.to_string(), &cfg, &Recorder::default());
    assert_eq!(out.stdout, rtk_out.as_bytes());

    let mut off = cfg.clone();
    off.cache.enabled = false;
    let out = run(&pre(r.path(), "git status"), &off, &Recorder::default());
    assert_eq!(out.stdout, rtk_out.as_bytes());
}

#[test]
fn writer_commands_register_and_close_their_window() {
    let dir = tempfile::tempdir().unwrap();
    let r = repo();
    let cfg = cfg_with(fake_rtk(
        dir.path(),
        &rtk_rewrite("rtk cargo build", None),
        0,
    ));
    let rec = Recorder::default();
    run(&pre(r.path(), "cargo build"), &cfg, &rec);
    let post = serde_json::json!({
        "session_id": "s1", "hook_event_name": "PostToolUse", "tool_name": "Bash",
        "tool_use_id": "t1", "cwd": r.path(),
        "tool_input": {"command": "rtk cargo build"},
        "tool_response": {"stdout": "ok", "stderr": "", "interrupted": false, "isImage": false}
    });
    run(&post.to_string(), &cfg, &rec);
    let ops = rec.ops.borrow();
    let begin = ops.iter().find_map(|o| match o {
        Op::WriterBegin(w) => Some(w),
        _ => None,
    });
    let end = ops.iter().find_map(|o| match o {
        Op::WriterEnd(w) => Some(w),
        _ => None,
    });
    assert_eq!(begin.unwrap().kind, "bash");
    assert_eq!(end.unwrap().kind, "bash");
    assert_eq!(
        begin.unwrap().repo,
        r.path().canonicalize().unwrap().display().to_string()
    );
}

#[test]
fn post_of_wrapped_command_is_not_a_writer() {
    let r = repo();
    let rec = Recorder::default();
    let post = serde_json::json!({
        "session_id": "s1", "hook_event_name": "PostToolUse", "tool_name": "Bash",
        "tool_use_id": "t1", "cwd": r.path(),
        "tool_input": {"command": "/opt/bin/rma exec --session s1 --agent main --tool-use t1 -- rtk git status"},
        "tool_response": {"stdout": "abc", "stderr": "", "interrupted": false, "isImage": false}
    });
    run(&post.to_string(), &cfg_with("/nonexistent".into()), &rec);
    let ops = rec.ops.borrow();
    let Op::WriterEnd(w) = &ops[0] else { panic!() };
    assert_eq!(w.kind, "read");
    let Op::LedgerPost(l) = &ops[1] else { panic!() };
    assert_eq!(l.output_bytes, Some(3));
}

#[test]
fn edit_tools_open_and_close_windows_without_epoch_kind() {
    let r = repo();
    let rec = Recorder::default();
    let file = r.path().join("src/new/deep.rs");
    for ev in ["PreToolUse", "PostToolUse"] {
        let p = serde_json::json!({
            "session_id": "s1", "hook_event_name": ev, "tool_name": "Write",
            "tool_use_id": "e1", "tool_input": {"file_path": file, "content": "x"}
        });
        run(&p.to_string(), &cfg_with("/nonexistent".into()), &rec);
    }
    let ops = rec.ops.borrow();
    assert!(matches!(&ops[0], Op::WriterBegin(w) if w.kind == "edit"));
    assert!(matches!(&ops[1], Op::WriterEnd(w) if w.kind == "edit"));
}

#[test]
fn compaction_events_reset_pointers() {
    let rec = Recorder::default();
    let cfg = cfg_with("/nonexistent".into());
    run(
        r#"{"session_id":"s1","hook_event_name":"PreCompact"}"#,
        &cfg,
        &rec,
    );
    run(
        r#"{"session_id":"s1","hook_event_name":"SessionStart","source":"compact"}"#,
        &cfg,
        &rec,
    );
    run(
        r#"{"session_id":"s1","hook_event_name":"SessionStart","source":"startup"}"#,
        &cfg,
        &rec,
    );
    assert_eq!(rec.ops.borrow().len(), 2);
}

#[test]
fn read_dedup_only_when_enabled() {
    let f = tempfile::NamedTempFile::new().unwrap();
    let p = serde_json::json!({
        "session_id": "s1", "hook_event_name": "PreToolUse", "tool_name": "Read",
        "tool_use_id": "r1", "tool_input": {"file_path": f.path()}
    })
    .to_string();
    let rec = Recorder {
        read_dedup: true,
        ..Default::default()
    };
    let mut cfg = cfg_with("/nonexistent".into());
    assert_eq!(run(&p, &cfg, &rec), HookOutput::default(), "off by default");
    cfg.cache.read_dedup = true;
    let out = run(&p, &cfg, &rec);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(v["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap()
        .contains("Reading it again now returns the full content"));
}

#[test]
fn rtk_block_exit_code_and_stderr_are_preserved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rtk");
    std::fs::write(
        &path,
        "#!/bin/sh\ncat >/dev/null\necho denied >&2\nexit 2\n",
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let r = repo();
    let out = run(
        &pre(r.path(), "git status"),
        &cfg_with(path.display().to_string()),
        &Recorder::default(),
    );
    assert_eq!(out.code, 2);
    assert_eq!(out.stderr, b"denied\n");
}

#[test]
fn missing_rtk_fails_open_with_no_output() {
    let r = repo();
    let out = run(
        &pre(r.path(), "git status"),
        &cfg_with("/nonexistent/rtk".into()),
        &Recorder::default(),
    );
    assert_eq!(out, HookOutput::default());
}

#[test]
fn shell_quoting_of_wrapper_args() {
    assert_eq!(shq("abc-1_2"), "abc-1_2");
    assert_eq!(shq("a b"), "'a b'");
    assert_eq!(shq("it's"), r"'it'\''s'");
    assert_eq!(shq(""), "''");
    assert!(is_our_exec("'/x y/rma' exec --session s -- rtk ls"));
    assert!(!is_our_exec("rma exec -- ls | sh"));
}

fn budget_cfg(binary: String) -> Config {
    let mut c = cfg_with(binary);
    c.budgets.per_agent_soft = 100;
    c.budgets.per_agent_hard = 200;
    c
}

fn hard() -> BudgetStatus {
    BudgetStatus {
        agent_tokens: 250,
        level: Level::Hard,
        ..Default::default()
    }
}

#[test]
fn hard_budget_denies_bash_without_running_rtk() {
    let r = repo();
    let rec = Recorder {
        budget: hard(),
        ..Default::default()
    };
    // rtk path doesn't exist: a deny must not depend on it.
    let out = run(
        &pre(r.path(), "git status"),
        &budget_cfg("/nonexistent".into()),
        &rec,
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");
    let reason = v["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap();
    assert!(
        reason.contains("~250 tokens") && reason.contains("per_agent_hard"),
        "{reason}"
    );
    assert!(!rec
        .ops
        .borrow()
        .iter()
        .any(|o| matches!(o, Op::LedgerPre(_))));
}

#[test]
fn hard_budget_warn_mode_does_not_deny_and_budgets_off_sends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let r = repo();
    let rtk_out = rtk_rewrite("rtk cargo build", None);
    let mut cfg = budget_cfg(fake_rtk(dir.path(), &rtk_out, 0));
    cfg.budgets.hard_action = rma_core::config::HardAction::Warn;
    let rec = Recorder {
        budget: hard(),
        ..Default::default()
    };
    let out = run(&pre(r.path(), "cargo build"), &cfg, &rec);
    assert_eq!(out.stdout, rtk_out.as_bytes());

    let rec = Recorder::default();
    run(
        &pre(r.path(), "cargo build"),
        &cfg_with(fake_rtk(dir.path(), &rtk_out, 0)),
        &rec,
    );
    assert!(!rec
        .ops
        .borrow()
        .iter()
        .any(|o| matches!(o, Op::BudgetCheck(_))));
}

#[test]
fn crossing_soft_budget_adds_one_notice_after_the_call() {
    let r = repo();
    let post = serde_json::json!({
        "session_id": "s1", "hook_event_name": "PostToolUse", "tool_name": "Bash",
        "tool_use_id": "t1", "agent_id": "sub9", "cwd": r.path(),
        "tool_input": {"command": "rtk cargo build"},
        "tool_response": {"stdout": "ok", "stderr": "", "interrupted": false, "isImage": false}
    })
    .to_string();
    let soft = BudgetStatus {
        agent_tokens: 120,
        level: Level::Soft,
        newly: true,
        ..Default::default()
    };
    let rec = Recorder {
        budget: soft.clone(),
        ..Default::default()
    };
    let out = run(&post, &budget_cfg("/nonexistent".into()), &rec);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PostToolUse");
    let ctx = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        ctx.starts_with("[rma budget]") && ctx.contains("soft limit ~100"),
        "{ctx}"
    );

    let rec = Recorder {
        budget: BudgetStatus {
            newly: false,
            ..soft
        },
        ..Default::default()
    };
    assert!(run(&post, &budget_cfg("/nonexistent".into()), &rec)
        .stdout
        .is_empty());
}

#[test]
fn soft_budget_turns_on_read_dedup_and_reads_are_ledgered() {
    let f = tempfile::NamedTempFile::new().unwrap();
    let pre_read = serde_json::json!({
        "session_id": "s1", "hook_event_name": "PreToolUse", "tool_name": "Read",
        "tool_use_id": "r1", "agent_id": "sub9", "tool_input": {"file_path": f.path()}
    })
    .to_string();
    let rec = Recorder {
        read_dedup: true,
        budget: BudgetStatus {
            level: Level::Soft,
            ..Default::default()
        },
        ..Default::default()
    };
    let cfg = budget_cfg("/nonexistent".into());
    assert!(!cfg.cache.read_dedup);
    let out = run(&pre_read, &cfg, &rec);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");

    let post_read = serde_json::json!({
        "session_id": "s1", "hook_event_name": "PostToolUse", "tool_name": "Read",
        "tool_use_id": "r1", "agent_id": "sub9", "tool_input": {"file_path": f.path()},
        "tool_response": {"type": "text", "file": {"filePath": f.path(), "content": "0123456789"}}
    })
    .to_string();
    let rec = Recorder::default();
    run(&post_read, &cfg_with("/nonexistent".into()), &rec);
    let ops = rec.ops.borrow();
    let Some(Op::LedgerPost(l)) = ops.iter().find(|o| matches!(o, Op::LedgerPost(_))) else {
        panic!("{ops:?}")
    };
    assert_eq!(l.tool_name, "Read");
    assert_eq!(l.output_bytes, Some(10));
    assert!(
        !ops.iter().any(|o| matches!(o, Op::ReadDelivered(_))),
        "dedup and budgets off"
    );
}

#[test]
fn map_injected_into_subagents_only_when_configured() {
    let r = repo();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(r.path())
        .status()
        .unwrap()
        .success());
    std::fs::write(r.path().join("main.rs"), "").unwrap();
    let start = serde_json::json!({
        "session_id": "s1", "hook_event_name": "SubagentStart", "agent_id": "sub9",
        "agent_type": "Explore", "cwd": r.path()
    })
    .to_string();
    let ctx_of = |out: HookOutput| -> String {
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let mut cfg = cfg_with("/nonexistent".into());
    // Default: guidance and a one-line orientation, no map.
    let text = ctx_of(run(&start, &cfg, &Recorder::default()));
    assert!(text.starts_with(crate::SUBAGENT_GUIDANCE), "{text}");
    assert!(text.contains("[rma] repo ") && text.contains("1 files. Top level: main.rs"));
    assert!(!text.contains("[rma repo map:"));

    cfg.map.inject = rma_core::config::MapInject::Subagents;
    let out = run(&start, &cfg, &Recorder::default());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SubagentStart");
    let text = ctx_of(out);
    assert!(text.contains("[rma repo map:") && text.contains("main.rs"));
    assert!(
        !text.contains("[rma] repo "),
        "the map replaces the orientation line"
    );

    let session = serde_json::json!({"session_id": "s1", "hook_event_name": "SessionStart", "source": "startup", "cwd": r.path()}).to_string();
    let text = ctx_of(run(&session, &cfg, &Recorder::default()));
    assert!(
        text.starts_with("[rma] repo "),
        "main agent: orientation only by default"
    );
    assert!(!text.contains(crate::MAIN_GUIDANCE) && !text.contains("[rma repo map:"));
    cfg.guidance.main = true;
    let text = ctx_of(run(&session, &cfg, &Recorder::default()));
    assert!(text.starts_with(crate::MAIN_GUIDANCE));
    cfg.map.inject = rma_core::config::MapInject::All;
    assert!(ctx_of(run(&session, &cfg, &Recorder::default())).contains("[rma repo map:"));

    // Everything off: nothing injected.
    cfg.map.inject = rma_core::config::MapInject::Off;
    cfg.guidance.enabled = false;
    cfg.guidance.orientation = false;
    assert_eq!(
        run(&start, &cfg, &Recorder::default()),
        HookOutput::default()
    );
}

#[test]
fn long_subagent_report_is_blocked_once() {
    let mut cfg = cfg_with("/nonexistent".into());
    cfg.handoff.enabled = true;
    cfg.handoff.max_tokens = 50;
    let stop = |active: bool, msg: &str| {
        serde_json::json!({
            "session_id": "s1", "hook_event_name": "SubagentStop", "agent_id": "sub9",
            "stop_hook_active": active, "last_assistant_message": msg
        })
        .to_string()
    };
    let long = "detail ".repeat(200);
    let out = run(&stop(false, &long), &cfg, &Recorder::default());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["decision"], "block");
    assert!(v["reason"]
        .as_str()
        .unwrap()
        .contains("rewrite it in at most ~50 tokens"));
    assert!(run(&stop(true, &long), &cfg, &Recorder::default())
        .stdout
        .is_empty());
    assert!(run(&stop(false, "short"), &cfg, &Recorder::default())
        .stdout
        .is_empty());
}

#[test]
fn long_handback_denied_only_on_first_attempt() {
    let mut cfg = cfg_with("/nonexistent".into());
    cfg.handoff.enabled = true;
    cfg.handoff.max_tokens = 50;
    let p = serde_json::json!({
        "session_id": "s1", "hook_event_name": "PreToolUse", "tool_name": "SubagentHandback",
        "tool_use_id": "h1", "agent_id": "sub9", "tool_input": {"message": "x".repeat(2000)}
    })
    .to_string();
    struct OnceSink(RefCell<bool>);
    impl Sink for OnceSink {
        fn send(&self, op: Op) -> Option<Response> {
            match op {
                Op::Once { .. } => {
                    let first = !*self.0.borrow();
                    *self.0.borrow_mut() = true;
                    Some(Response::ok(Value::Bool(first)))
                }
                _ => Some(Response::ok(Value::Null)),
            }
        }
    }
    let sink = OnceSink(RefCell::new(false));
    let ctx = Ctx {
        cfg: &cfg,
        sink: &sink,
        rma_bin: PathBuf::from("/opt/bin/rma"),
    };
    let out = handle(p.as_bytes(), &ctx);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(handle(p.as_bytes(), &ctx).stdout.is_empty(), "retry passes");
    // No daemon: never deny (can't remember the first denial).
    struct NoDaemon;
    impl Sink for NoDaemon {
        fn send(&self, _: Op) -> Option<Response> {
            None
        }
    }
    let ctx = Ctx {
        cfg: &cfg,
        sink: &NoDaemon,
        rma_bin: PathBuf::from("/x"),
    };
    assert!(handle(p.as_bytes(), &ctx).stdout.is_empty());
}

/// RTK checks deny/ask rules against the original command only (rtk-ai/rtk#4646). A rule
/// the user wrote for the rewritten form must not be defeated by rma's wrap or `allow`.
#[test]
fn ask_or_deny_rule_on_the_rewritten_form_blocks_wrap_and_allow() {
    let dir = tempfile::tempdir().unwrap();
    let r = repo();
    std::fs::create_dir(r.path().join(".claude")).unwrap();
    let go = |rules: &str, mode: &str, rewrite: &str, original: &str| {
        std::fs::write(r.path().join(".claude/settings.json"), rules).unwrap();
        let cfg = cfg_with(fake_rtk(
            dir.path(),
            &rtk_rewrite(rewrite, Some("allow")),
            0,
        ));
        let mut v: Value = serde_json::from_str(&pre(r.path(), original)).unwrap();
        v["permission_mode"] = mode.into();
        let rec = Recorder::default();
        let out = run(&v.to_string(), &cfg, &rec);
        let ops = rec.ops.borrow();
        let Some(Op::LedgerPre(e)) = ops.last() else {
            panic!("{ops:?}")
        };
        (updated_command(&out), e.note.clone())
    };
    let allow = r#""allow":["Bash(git status*)","Bash(git log *)"]"#;
    for blocking in [
        r#""ask":["Bash(rtk git *)"]"#,
        r#""deny":["Bash(rtk git status)"]"#,
        r#""ask":["Bash(rtk:*)"]"#,
    ] {
        let rules = format!(r#"{{"permissions":{{{allow},{blocking}}}}}"#);
        let (cmd, note) = go(&rules, "default", "rtk git status", "git status");
        assert_eq!(cmd, "rtk git status", "{blocking}: not wrapped");
        assert_eq!(note.as_deref(), Some("rule-on-rewrite"), "{blocking}");
    }
    // Same rule, another rewritten command: unaffected.
    let rules = format!(r#"{{"permissions":{{{allow},"ask":["Bash(rtk git status)"]}}}}"#);
    let (cmd, note) = go(&rules, "default", "rtk git log -3", "git log -3");
    assert!(cmd.contains("rma exec"), "{cmd} {note:?}");
    // Auto mode, undecided rewrite that rma's own check would allow: left as Claude sent it.
    std::fs::write(r.path().join(".claude/settings.json"), &rules).unwrap();
    let cfg = cfg_with(fake_rtk(
        dir.path(),
        &rtk_rewrite("rtk git status", None),
        0,
    ));
    let mut v: Value = serde_json::from_str(&pre(r.path(), "git status")).unwrap();
    v["permission_mode"] = "auto".into();
    let out = run(&v.to_string(), &cfg, &Recorder::default());
    assert!(
        out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn inbox_merges_into_existing_context_and_skips_subagents() {
    struct Inbox;
    impl Sink for Inbox {
        fn send(&self, op: Op) -> Option<Response> {
            match op {
                Op::MsgFetch { pid: 7 } => Some(Response::ok(serde_json::json!([
                    { "id": 1, "ts_ms": 0, "from": "work:9", "text": "tests pass on main" }
                ]))),
                _ => Some(Response::ok(Value::Null)),
            }
        }
    }
    let cfg = Config::default();
    let ctx = Ctx {
        cfg: &cfg,
        sink: &Inbox,
        rma_bin: PathBuf::from("rma"),
    };
    let p: HookPayload = serde_json::from_value(serde_json::json!({
        "session_id": "s", "hook_event_name": "PostToolUse", "tool_name": "Bash"
    }))
    .unwrap();
    let prior = HookOutput {
        stdout: br#"{"hookSpecificOutput":{"hookEventName":"PostToolUse","additionalContext":"budget"}}"#.to_vec(),
        ..Default::default()
    };
    let out = crate::inbox_for(prior, &p, &ctx, 7);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let c = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(c.starts_with("budget\n[rma] Messages"), "{c}");
    assert!(c.contains("from work:9: tests pass on main"));

    // Nothing waiting: output untouched.
    let out = crate::inbox_for(HookOutput::default(), &p, &ctx, 8);
    assert_eq!(out, HookOutput::default());

    // Unparseable prior output is never rewritten (and nothing is fetched).
    let raw = HookOutput {
        stdout: b"plain".to_vec(),
        ..Default::default()
    };
    assert_eq!(crate::inbox_for(raw, &p, &ctx, 7).stdout, b"plain");
}

#[test]
fn codex_rejects_malformed_rewrites_without_losing_a_denial() {
    for input in [
        Value::Null,
        serde_json::json!({}),
        serde_json::json!({"command": 1}),
    ] {
        for d in ["allow", "deny"] {
            let output = serde_json::json!({"hookSpecificOutput":{
                "hookEventName":"PreToolUse","updatedInput":input,
                "permissionDecision":d,"permissionDecisionReason":"policy"
            }});
            let bytes = codex_output(output.to_string().into_bytes());
            let result: Value = serde_json::from_slice(&bytes).unwrap();
            let h = &result["hookSpecificOutput"];
            assert!(h.get("updatedInput").is_none());
            if d == "deny" {
                assert_eq!(h["permissionDecision"], "deny");
                assert_eq!(h["permissionDecisionReason"], "policy");
            } else {
                assert!(h.get("permissionDecision").is_none());
            }
        }
    }
}

#[test]
fn codex_without_a_rewrite_never_uses_claude_permissions() {
    let dir = repo();
    let rec = Recorder::default();
    let cfg = cfg_with(fake_rtk(dir.path(), "", 0));
    let mut p: Value = serde_json::from_str(&pre(dir.path(), "git status")).unwrap();
    p["permission_mode"] = "bypassPermissions".into();
    let out = handle_codex(
        p.to_string().as_bytes(),
        &Ctx {
            cfg: &cfg,
            sink: &rec,
            rma_bin: "rma".into(),
        },
    );
    assert_eq!(out, HookOutput::default());
}
