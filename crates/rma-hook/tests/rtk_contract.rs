//! Contract with the real `rtk hook claude`: the behaviour rma builds on, pinned so an RTK
//! update that changes it fails here instead of in users' sessions. Skipped when `rtk` is
//! not on PATH (CI installs rtk-oss). Each assertion names what in rma depends on it and,
//! where one is open, the upstream issue or PR that would change it.
//!
//! Verified against rtk 1.3.0.

use rma_hook::rtk::{parse_decision, RtkDecision};
use std::io::Write;
use std::process::{Command, Stdio};

fn rtk_available() -> bool {
    Command::new("rtk")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

macro_rules! require_rtk {
    () => {
        if !rtk_available() {
            assert!(
                std::env::var_os("RMA_REQUIRE_RTK").is_none(),
                "RMA_REQUIRE_RTK is set but `rtk` is not on PATH"
            );
            eprintln!("SKIP: `rtk` not installed");
            return;
        }
    };
}

struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    /// A project dir (a git repo) and an empty user-level Claude config.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("cfg")).unwrap();
        std::fs::write(dir.path().join("cfg/settings.json"), "{}").unwrap();
        std::fs::create_dir_all(dir.path().join("proj/.claude")).unwrap();
        let ok = Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path().join("proj"))
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "git init");
        Self { dir }
    }

    fn proj(&self) -> std::path::PathBuf {
        self.dir.path().join("proj")
    }

    /// Project-level permissions (`.claude/settings.json`).
    fn rules(&self, permissions: &str) -> &Self {
        std::fs::write(
            self.proj().join(".claude/settings.json"),
            format!(r#"{{"permissions":{permissions}}}"#),
        )
        .unwrap();
        self
    }

    fn hook(&self, cmd: &str, mode: &str) -> (i32, Vec<u8>, RtkDecision) {
        let payload = serde_json::json!({
            "session_id": "contract",
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_use_id": "t1",
            "cwd": self.proj(),
            "permission_mode": mode,
            "tool_input": {"command": cmd},
        });
        let mut child = Command::new("rtk")
            .args(["hook", "claude"])
            .current_dir(self.proj())
            .env("CLAUDE_CONFIG_DIR", self.dir.path().join("cfg"))
            .env("RTK_DB_PATH", self.dir.path().join("history.db"))
            .env_remove("CLAUDE_PROJECT_DIR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        let d = parse_decision(&out.stdout);
        (out.status.code().unwrap_or(-1), out.stdout, d)
    }
}

fn decision(env: &Env, cmd: &str, mode: &str) -> RtkDecision {
    let (code, _, d) = env.hook(cmd, mode);
    assert_eq!(code, 0, "rtk hook must exit 0 ({cmd})");
    d
}

/// The output shape `parse_decision` and `try_wrap` read.
#[test]
fn rewrite_shape() {
    require_rtk!();
    let env = Env::new();
    let (code, stdout, d) = env.hook("git status", "default");
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_slice(&stdout).expect("JSON on stdout");
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PreToolUse");
    assert_eq!(d.updated_command.as_deref(), Some("rtk git status"));
}

/// rma wraps only what RTK allowed (or what its own check allows): RTK must answer `allow`
/// when the user's rules cover the original command, from the project's settings.json or
/// settings.local.json, and leave the decision open otherwise.
#[test]
fn allow_follows_the_users_rules() {
    require_rtk!();
    let env = Env::new();
    assert_eq!(
        decision(&env, "git status", "default").permission_decision,
        None
    );
    env.rules(r#"{"allow":["Bash(git status*)"]}"#);
    assert_eq!(
        decision(&env, "git status", "default")
            .permission_decision
            .as_deref(),
        Some("allow")
    );
    std::fs::remove_file(env.proj().join(".claude/settings.json")).unwrap();
    std::fs::write(
        env.proj().join(".claude/settings.local.json"),
        r#"{"permissions":{"allow":["Bash(git status*)"]}}"#,
    )
    .unwrap();
    assert_eq!(
        decision(&env, "git status", "default")
            .permission_decision
            .as_deref(),
        Some("allow"),
        "settings.local.json"
    );
}

/// `allow` only when every segment is covered: a chain with an uncovered write stays open.
#[test]
fn chains_need_every_segment_covered() {
    require_rtk!();
    let env = Env::new();
    env.rules(r#"{"allow":["Bash(git status*)","Bash(git log *)"]}"#);
    let d = decision(&env, "git status && git log -3", "default");
    assert_eq!(
        d.updated_command.as_deref(),
        Some("rtk git status && rtk git log -3")
    );
    assert_eq!(d.permission_decision.as_deref(), Some("allow"));
    let d = decision(&env, "git status && rm -rf x", "default");
    assert_eq!(
        d.permission_decision, None,
        "uncovered `rm` must not be allowed"
    );
    // Segments RTK doesn't handle stay as written (`cd`, pipe targets): `wrap_points`
    // wraps only the `rtk …` segments.
    let d = decision(&env, "cd src && git status", "default");
    assert_eq!(
        d.updated_command.as_deref(),
        Some("cd src && rtk git status")
    );
}

/// An ask or deny rule on the original command: never `allow` (rma would then wrap a call
/// the user wanted to confirm). Deny: no output at all.
#[test]
fn ask_and_deny_on_the_original_command() {
    require_rtk!();
    let env = Env::new();
    env.rules(r#"{"allow":["Bash(git status*)"],"ask":["Bash(git status*)"]}"#);
    assert_ne!(
        decision(&env, "git status", "default")
            .permission_decision
            .as_deref(),
        Some("allow")
    );
    env.rules(r#"{"deny":["Bash(git status*)"]}"#);
    let (code, stdout, _) = env.hook("git status", "default");
    assert_eq!(code, 0);
    assert!(stdout.is_empty(), "{}", String::from_utf8_lossy(&stdout));
}

/// rtk-ai/rtk#4646: RTK matches ask rules against the original command only, so it allows
/// a rewrite that an ask rule on the rewritten form covers. rma checks that itself
/// (`permissions::ask_or_deny_matches`, ledger note `rule-on-rewrite`). If this starts
/// failing, RTK fixed it: the check in rma stays harmless, update this test.
#[test]
fn ask_rule_on_the_rewritten_form_is_not_seen_by_rtk() {
    require_rtk!();
    let env = Env::new();
    env.rules(r#"{"allow":["Bash(git status*)"],"ask":["Bash(rtk git *)"]}"#);
    assert_eq!(
        decision(&env, "git status", "default")
            .permission_decision
            .as_deref(),
        Some("allow")
    );
}

/// rma's `try_wrap` wraps undecided rewrites under bypassPermissions itself; RTK leaves
/// the decision open there (rtk-ai/rtk#1648 discusses it). An `ask`/`deny` here would
/// break that branch.
#[test]
fn bypass_permissions_leaves_the_decision_open() {
    require_rtk!();
    let env = Env::new();
    let d = decision(&env, "git status", "bypassPermissions");
    assert_eq!(d.updated_command.as_deref(), Some("rtk git status"));
    assert_eq!(d.permission_decision, None);
}

/// Commands RTK doesn't rewrite produce no output: rma's `own_wrap` (sed prints, `echo`)
/// and the auto-mode logic treat empty stdout as "no rewrite".
#[test]
fn no_output_for_commands_rtk_does_not_rewrite() {
    require_rtk!();
    let env = Env::new();
    for cmd in ["sed -n 1,5p a.txt", "echo hi", "echo hi > out.txt"] {
        let (code, stdout, _) = env.hook(cmd, "default");
        assert_eq!(code, 0, "{cmd}");
        assert!(
            stdout.is_empty(),
            "{cmd}: {}",
            String::from_utf8_lossy(&stdout)
        );
    }
}

/// An env prefix is kept in front of the rewritten segment, and the call stays undecided
/// even with a rule for the bare command. `own_allow` refuses env prefixes for the same
/// reason.
#[test]
fn env_prefix_is_kept_and_undecided() {
    require_rtk!();
    let env = Env::new();
    env.rules(r#"{"allow":["Bash(git status*)"]}"#);
    let d = decision(&env, "FOO=1 git status", "default");
    assert_eq!(d.updated_command.as_deref(), Some("FOO=1 rtk git status"));
    assert_eq!(d.permission_decision, None);
}
