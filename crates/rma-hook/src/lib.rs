//! Hook entry point (`rma hook claude`).
//!
//! M1 behaviour is a pure passthrough plus ledger:
//! - `PreToolUse` (Bash): run `rtk hook claude` on the same stdin and forward its stdout,
//!   stderr and exit code unchanged; record (original command, RTK's rewrite).
//! - `PostToolUse` / `PostToolUseFailure` (Bash): record the bytes the agent received.
//!   Emits nothing, so it never conflicts with RTK's own PostToolUse hook.
//!
//! Everything fails open: no daemon, a broken payload, a missing or slow rtk — the agent's
//! command still runs, at worst without RTK's rewrite.

pub mod daemon;
pub mod rtk;

use rma_core::protocol::{now_ms, LedgerPost, LedgerPre, Op};
use rma_core::{Config, HookPayload};
use std::time::Duration;

/// What the hook process writes and its exit code.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct HookOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub code: i32,
}

/// Where ledger events go. The real one is the daemon; tests record them.
pub trait Sink {
    fn send(&self, op: Op);
}

impl Sink for Option<rma_core::client::Client> {
    fn send(&self, op: Op) {
        if let Some(c) = self {
            // Fail open: a lost ledger row is acceptable, a broken agent call is not.
            let _ = c.call(op);
        }
    }
}

pub fn handle(stdin: &[u8], cfg: &Config, sink: &dyn Sink) -> HookOutput {
    let payload = HookPayload::parse(stdin).ok();
    match payload.as_ref().map(|p| (p.event(), p.tool())) {
        Some(("PreToolUse", "Bash")) => pre_bash(stdin, payload.as_ref(), cfg, sink),
        // Unparseable payload: let RTK decide, exactly as if we weren't installed.
        None => passthrough(stdin, cfg).0,
        Some((ev @ ("PostToolUse" | "PostToolUseFailure"), "Bash")) => {
            if cfg.ledger.enabled {
                if let Some(p) = &payload {
                    sink.send(Op::LedgerPost(post_entry(
                        p,
                        ev == "PostToolUseFailure",
                        cfg,
                    )));
                }
            }
            HookOutput::default()
        }
        Some(_) => HookOutput::default(),
    }
}

fn passthrough(stdin: &[u8], cfg: &Config) -> (HookOutput, bool) {
    let timeout = Duration::from_millis(cfg.rtk.hook_timeout_ms);
    match rtk::run_hook(&cfg.rtk.binary, stdin, timeout) {
        Ok(rtk::RtkRun::Done(c)) => (
            HookOutput {
                stdout: c.stdout,
                stderr: c.stderr,
                code: c.code,
            },
            true,
        ),
        // Not installed, timed out or failed to spawn: no rewrite, command runs as-is.
        Ok(rtk::RtkRun::NotFound | rtk::RtkRun::TimedOut) | Err(_) => {
            (HookOutput::default(), false)
        }
    }
}

fn pre_bash(stdin: &[u8], p: Option<&HookPayload>, cfg: &Config, sink: &dyn Sink) -> HookOutput {
    let (out, _ran) = passthrough(stdin, cfg);
    if let (Some(p), true) = (p, cfg.ledger.enabled) {
        let decision = if out.code == 0 {
            rtk::parse_decision(&out.stdout)
        } else {
            rtk::RtkDecision::default()
        };
        let original = p.command().map(str::to_owned);
        let rewritten = decision.updated_command.is_some() && decision.updated_command != original;
        let final_cmd = decision.updated_command.or_else(|| original.clone());
        let agent = p.agent();
        let keep = |s: Option<String>| s.filter(|_| cfg.ledger.record_commands);
        sink.send(Op::LedgerPre(LedgerPre {
            ts_ms: now_ms(),
            session_id: agent.session_id,
            agent: agent.agent,
            agent_type: p.agent_type.clone(),
            tool_use_id: p.tool_use_id.clone().unwrap_or_default(),
            tool_name: "Bash".into(),
            cwd: p.cwd.clone(),
            original_cmd: keep(original),
            final_cmd: keep(final_cmd),
            rtk_rewritten: rewritten,
            cache_status: "bypass".into(),
        }));
    }
    out
}

fn post_entry(p: &HookPayload, failed: bool, cfg: &Config) -> LedgerPost {
    let agent = p.agent();
    LedgerPost {
        ts_ms: now_ms(),
        session_id: agent.session_id,
        agent: agent.agent,
        agent_type: p.agent_type.clone(),
        tool_use_id: p.tool_use_id.clone().unwrap_or_default(),
        tool_name: p.tool().to_owned(),
        final_cmd: p
            .command()
            .map(str::to_owned)
            .filter(|_| cfg.ledger.record_commands),
        output_bytes: p.bash_output_bytes(),
        duration_ms: p.duration_ms,
        failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::fs::PermissionsExt;

    #[derive(Default)]
    struct Recorder(RefCell<Vec<Op>>);
    impl Sink for Recorder {
        fn send(&self, op: Op) {
            self.0.borrow_mut().push(op);
        }
    }

    /// A fake `rtk` that prints a fixed response, so unit tests don't depend on RTK.
    fn fake_rtk(dir: &std::path::Path, stdout: &str, code: i32) -> String {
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

    const PRE: &str = r#"{"session_id":"s1","hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"t1","agent_id":"sub9","agent_type":"Explore","cwd":"/r","tool_input":{"command":"git status","description":"d"}}"#;
    const RTK_OUT: &str = r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","updatedInput":{"command":"rtk git status","description":"d"}}}"#;

    #[test]
    fn pre_bash_forwards_rtk_output_byte_for_byte_and_records_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg_with(fake_rtk(dir.path(), RTK_OUT, 0));
        let rec = Recorder::default();
        let out = handle(PRE.as_bytes(), &cfg, &rec);
        assert_eq!(out.stdout, RTK_OUT.as_bytes());
        assert_eq!(out.code, 0);
        let ops = rec.0.borrow();
        let Op::LedgerPre(e) = &ops[0] else {
            panic!("expected LedgerPre, got {ops:?}")
        };
        assert_eq!(e.agent, "sub9");
        assert_eq!(e.agent_type.as_deref(), Some("Explore"));
        assert_eq!(e.original_cmd.as_deref(), Some("git status"));
        assert_eq!(e.final_cmd.as_deref(), Some("rtk git status"));
        assert!(e.rtk_rewritten);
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
        let cfg = cfg_with(path.display().to_string());
        let rec = Recorder::default();
        let out = handle(PRE.as_bytes(), &cfg, &rec);
        assert_eq!(out.code, 2);
        assert_eq!(out.stderr, b"denied\n");
        let ops = rec.0.borrow();
        let Op::LedgerPre(e) = &ops[0] else { panic!() };
        assert!(!e.rtk_rewritten);
    }

    #[test]
    fn missing_rtk_fails_open_with_no_output() {
        let cfg = cfg_with("/nonexistent/rtk".into());
        let out = handle(PRE.as_bytes(), &cfg, &Recorder::default());
        assert_eq!(out, HookOutput::default());
    }

    #[test]
    fn post_records_output_bytes_and_prints_nothing() {
        let cfg = cfg_with("/nonexistent/rtk".into());
        let rec = Recorder::default();
        let post = r#"{"session_id":"s1","hook_event_name":"PostToolUse","tool_name":"Bash","tool_use_id":"t1","tool_input":{"command":"rtk git status"},"tool_response":{"stdout":"abc","stderr":"de","interrupted":false,"isImage":false}}"#;
        let out = handle(post.as_bytes(), &cfg, &rec);
        assert_eq!(out, HookOutput::default());
        let ops = rec.0.borrow();
        let Op::LedgerPost(e) = &ops[0] else { panic!() };
        assert_eq!(e.agent, "main");
        assert_eq!(e.output_bytes, Some(5));
        assert!(!e.failed);
    }

    #[test]
    fn record_commands_false_drops_command_text() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = cfg_with(fake_rtk(dir.path(), RTK_OUT, 0));
        cfg.ledger.record_commands = false;
        let rec = Recorder::default();
        handle(PRE.as_bytes(), &cfg, &rec);
        let ops = rec.0.borrow();
        let Op::LedgerPre(e) = &ops[0] else { panic!() };
        assert!(e.original_cmd.is_none() && e.final_cmd.is_none());
        assert!(e.rtk_rewritten);
    }

    #[test]
    fn other_events_are_ignored() {
        let cfg = cfg_with("/nonexistent/rtk".into());
        let rec = Recorder::default();
        let out = handle(
            br#"{"hook_event_name":"SessionStart","source":"startup"}"#,
            &cfg,
            &rec,
        );
        assert_eq!(out, HookOutput::default());
        assert!(rec.0.borrow().is_empty());
    }
}
