//! Calling the matching `rtk hook` adapter as a subprocess. This is the only way we integrate with RTK:
//! no linking, no vendoring (RTK's default binary contains BUSL-1.1 code; see
//! docs/VERIFIED_ASSUMPTIONS.md §5).

use anyhow::{Context, Result};
use serde_json::Value;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::Duration;
use wait_timeout::ChildExt;

/// Raw result of a child process, forwarded byte-for-byte to Claude Code.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Captured {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub code: i32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RtkRun {
    Done(Captured),
    /// The binary isn't installed / not executable.
    NotFound,
    /// Killed after the timeout.
    TimedOut,
}

/// Run `<binary> hook claude` with `stdin` as input.
pub fn run_hook(binary: &str, stdin: &[u8], timeout: Duration) -> Result<RtkRun> {
    run_for(super::Host::Claude, binary, stdin, timeout)
}

pub(super) fn run_for(
    host: super::Host,
    binary: &str,
    stdin: &[u8],
    timeout: Duration,
) -> Result<RtkRun> {
    let adapter = match host {
        super::Host::Claude => "claude",
        super::Host::Codex => "codex",
    };
    let spawn = || {
        Command::new(binary)
            .args(["hook", adapter])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    };
    // ETXTBSY: the binary was just replaced (e.g. `cargo install`, or a test writing it)
    // while another process still held it open for writing. Brief retries cover it.
    let mut attempt = spawn();
    for _ in 0..5 {
        match &attempt {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(Duration::from_millis(10));
                attempt = spawn();
            }
            _ => break,
        }
    }
    let mut child = match attempt {
        Ok(c) => c,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(RtkRun::NotFound)
        }
        Err(e) => return Err(e).context("spawn rtk"),
    };

    // Feed stdin and drain stdout/stderr on threads so a chatty child can't deadlock us.
    let mut sin = child.stdin.take().context("rtk stdin")?;
    let input = stdin.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = sin.write_all(&input);
    });
    let mut sout = child.stdout.take().context("rtk stdout")?;
    let mut serr = child.stderr.take().context("rtk stderr")?;
    let out_t = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = sout.read_to_end(&mut b);
        b
    });
    let err_t = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = serr.read_to_end(&mut b);
        b
    });

    let status = match child.wait_timeout(timeout)? {
        Some(s) => s,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(RtkRun::TimedOut);
        }
    };
    let _ = writer.join();
    let stdout = out_t.join().unwrap_or_default();
    let stderr = err_t.join().unwrap_or_default();
    Ok(RtkRun::Done(Captured {
        stdout,
        stderr,
        code: status.code().unwrap_or(1),
    }))
}

/// What RTK decided, extracted from its PreToolUse JSON output.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RtkDecision {
    pub updated_command: Option<String>,
    pub permission_decision: Option<String>,
}

pub fn parse_decision(stdout: &[u8]) -> RtkDecision {
    let Ok(v) = serde_json::from_slice::<Value>(stdout) else {
        return RtkDecision::default();
    };
    let hso = &v["hookSpecificOutput"];
    RtkDecision {
        updated_command: hso["updatedInput"]["command"].as_str().map(str::to_owned),
        permission_decision: hso["permissionDecision"].as_str().map(str::to_owned),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rtk_rewrite_output() {
        let out = br#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecisionReason":"RTK auto-rewrite","updatedInput":{"command":"rtk git status","description":"x"}}}"#;
        let d = parse_decision(out);
        assert_eq!(d.updated_command.as_deref(), Some("rtk git status"));
        assert_eq!(d.permission_decision, None);
    }

    #[test]
    fn empty_or_garbage_output_is_no_decision() {
        assert_eq!(parse_decision(b""), RtkDecision::default());
        assert_eq!(parse_decision(b"not json"), RtkDecision::default());
    }

    #[test]
    fn missing_binary_is_not_found() {
        let r = run_hook("/nonexistent/rtk-xyz", b"{}", Duration::from_secs(1)).unwrap();
        assert_eq!(r, RtkRun::NotFound);
    }
}
