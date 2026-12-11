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
    fn new(rtk_binary: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("rma");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.toml"),
            format!("[daemon]\nautostart = false\n[rtk]\nbinary = \"{rtk_binary}\"\n"),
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
        let mut child = Command::new(env!("CARGO_BIN_EXE_rma"))
            .args(["hook", "claude"])
            .env("RMA_HOME", self.home())
            .env("RMA_CONFIG", self.home().join("config.toml"))
            // Keep a real rtk's own tracking away from the user's history.db.
            .env("RTK_DB_PATH", self.dir.path().join("rtk-history.db"))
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
            "[daemon]\nautostart = false\n[rtk]\nbinary = \"{}\"\n",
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
