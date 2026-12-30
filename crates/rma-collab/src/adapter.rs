//! How an agent is run. Every adapter uses the vendor's own CLI and its non-interactive
//! mode, or a person: no web sessions, cookies or private endpoints.
//!
//! Formats checked with Claude Code 2.1.358 and codex-cli 0.180.0
//! (docs/VERIFIED_ASSUMPTIONS.md §8).

use crate::message::Usage;
use rma_core::config::{AdapterKind, AgentAccess, CollabAgentConfig};
use serde_json::Value;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct Turn {
    /// Standing rules. Sent once per CLI session.
    pub system: String,
    pub prompt: String,
    /// Resume this session of the agent's CLI.
    pub session: Option<String>,
    /// Working directory (an empty one unless the agent may read the project).
    pub cwd: PathBuf,
    pub timeout: Duration,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    pub session: Option<String>,
    pub usage: Usage,
    /// `usage` is the total of the whole CLI session, not of this turn.
    pub cumulative: bool,
    /// Tool calls its CLI refused: nobody is there to approve them.
    pub denied: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterError {
    /// The CLI no longer has the session we asked it to resume.
    SessionLost,
    Cancelled,
    TimedOut(u64),
    Failed(String),
}

impl std::fmt::Display for AdapterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SessionLost => f.write_str("its CLI session is gone"),
            Self::Cancelled => f.write_str("stopped"),
            Self::TimedOut(s) => write!(f, "no answer within {s} s"),
            Self::Failed(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for AdapterError {}

pub trait Adapter: Send + Sync {
    /// Who receives what this agent is sent.
    fn provider(&self) -> String;
    /// Blocks until the agent answers. Must return soon after `cancel` is set.
    fn run(&self, turn: &Turn, cancel: &AtomicBool) -> Result<Reply, AdapterError>;
    /// Can continue its own session; otherwise every turn gets a snapshot.
    fn resumes(&self) -> bool {
        true
    }
    /// Its CLI has tools of its own that `access` governs.
    fn works_in_project(&self) -> bool {
        false
    }
    /// Not run by rma: the prompt is written to a file, the answer is imported.
    fn manual(&self) -> bool {
        false
    }
}

pub fn build(name: &str, c: &CollabAgentConfig) -> Arc<dyn Adapter> {
    let c = c.clone();
    match c.adapter.unwrap_or(AdapterKind::ManualBridge) {
        AdapterKind::ClaudeCode => Arc::new(ClaudeCode(c)),
        AdapterKind::CodexCli => Arc::new(CodexCli(c)),
        AdapterKind::Command => Arc::new(CommandLine(c)),
        AdapterKind::ManualBridge => Arc::new(Manual {
            name: name.into(),
            provider: c.provider,
        }),
    }
}

fn or<'a>(s: &'a str, default: &'a str) -> &'a str {
    if s.is_empty() {
        default
    } else {
        s
    }
}

// ---------------------------------------------------------------- Claude Code

pub struct ClaudeCode(pub CollabAgentConfig);

impl ClaudeCode {
    fn command(&self, t: &Turn) -> Command {
        let c = &self.0;
        let mut cmd = Command::new(or(&c.binary, "claude"));
        cmd.args(["-p", "--output-format", "json"]);
        if c.access == AgentAccess::Full {
            // As the user runs it. Edits inside the project pass; anything else needs one
            // of the user's allow rules.
            cmd.args(["--permission-mode", "acceptEdits"])
                .args(["--append-system-prompt", &t.system]);
        } else {
            // --safe-mode: no hooks (rma's own included), plugins, skills or CLAUDE.md.
            cmd.args(["--safe-mode", "--strict-mcp-config"])
                .args(["--permission-mode", "dontAsk"])
                .args(["--system-prompt", &t.system, "--tools"])
                .arg(match c.access {
                    AgentAccess::Read => "Read,Grep,Glob",
                    _ => "",
                });
        }
        if !c.model.is_empty() {
            cmd.args(["--model", &c.model]);
        }
        if !c.effort.is_empty() {
            cmd.args(["--effort", &c.effort]);
        }
        if let Some(s) = &t.session {
            cmd.args(["--resume", s]);
        }
        if !c.account.is_empty() && c.account != rma_core::peers::DEFAULT_ACCOUNT {
            cmd.env(
                "CLAUDE_CONFIG_DIR",
                rma_core::paths::accounts_dir().join(&c.account),
            );
        }
        // Set when rma itself runs inside a Claude Code session.
        cmd.env_remove("CLAUDECODE").env_remove("CLAUDE_PID");
        cmd
    }
}

impl Adapter for ClaudeCode {
    fn works_in_project(&self) -> bool {
        true
    }
    fn provider(&self) -> String {
        or(&self.0.provider, "Anthropic, through Claude Code").into()
    }
    fn run(&self, t: &Turn, cancel: &AtomicBool) -> Result<Reply, AdapterError> {
        let out = run_process(self.command(t), &t.prompt, t, cancel)?;
        parse_claude(&out)
    }
}

fn parse_claude(o: &Output) -> Result<Reply, AdapterError> {
    // With `--verbose` in the user's settings the result is the last item of an array.
    let v: Option<Value> = serde_json::from_str::<Value>(o.stdout.trim())
        .ok()
        .and_then(|v| match v {
            Value::Array(a) => a.into_iter().next_back(),
            v => Some(v),
        });
    let Some(v) = v.filter(|v| v["type"] == "result") else {
        return Err(o.failure("No conversation found"));
    };
    let text = v["result"].as_str().unwrap_or_default().to_string();
    if !o.ok || v["is_error"] == true || text.is_empty() {
        let why = if text.is_empty() {
            v["subtype"].as_str().unwrap_or("empty answer").to_string()
        } else {
            text
        };
        return Err(AdapterError::Failed(clip(&why)));
    }
    let n = |k: &str| v["usage"][k].as_u64().unwrap_or(0);
    let cached = n("cache_read_input_tokens");
    Ok(Reply {
        text,
        session: v["session_id"].as_str().map(String::from),
        usage: Usage {
            input: n("input_tokens") + n("cache_creation_input_tokens") + cached,
            cached,
            output: n("output_tokens"),
        },
        cumulative: false,
        denied: v["permission_denials"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|d| {
                let i = &d["tool_input"];
                let what = ["command", "file_path", "url"]
                    .iter()
                    .find_map(|k| i[*k].as_str())
                    .unwrap_or_default();
                clip(&format!(
                    "{}({what})",
                    d["tool_name"].as_str().unwrap_or("tool")
                ))
            })
            .collect(),
    })
}

// ---------------------------------------------------------------- Codex CLI

pub struct CodexCli(pub CollabAgentConfig);

impl CodexCli {
    fn command(&self, t: &Turn) -> Command {
        let c = &self.0;
        let mut cmd = Command::new(or(&c.binary, "codex"));
        cmd.arg("exec");
        if t.session.is_some() {
            cmd.arg("resume");
        }
        // `resume` has no --sandbox; the config key works for both.
        cmd.args(["--json", "--skip-git-repo-check"])
            .args(["-c", "approval_policy=\"never\""])
            .arg("-c")
            .arg(match c.access {
                AgentAccess::Full => "sandbox_mode=\"workspace-write\"",
                _ => "sandbox_mode=\"read-only\"",
            });
        if c.access != AgentAccess::Full {
            Self::isolate(&mut cmd, c.access);
        }
        if !c.model.is_empty() {
            cmd.args(["--model", &c.model]);
        }
        if !c.effort.is_empty() {
            cmd.args(["--effort", &c.effort]);
        }
        if let Some(s) = &t.session {
            cmd.arg(s);
        }
        cmd.arg("-");
        cmd
    }

    fn isolate(cmd: &mut Command, access: AgentAccess) {
        // The user's MCP servers and rules have no part in a discussion.
        cmd.args(["--ignore-user-config", "--ignore-rules"])
            .args(["--web-search", "disabled"]);
        for f in [
            "apps",
            "plugins",
            "hooks",
            "multi_agent",
            "image_generation",
        ] {
            cmd.args(["--disable", f]);
        }
        for f in ["browser_use", "computer_use"] {
            cmd.args(["--disable", f]);
        }
        if access == AgentAccess::None {
            // Without these Codex has no way to read a file (probed): it fails closed.
            for f in ["shell_tool", "unified_exec", "code_mode_host", "view_image"] {
                cmd.args(["--disable", f]);
            }
        }
    }
}

impl Adapter for CodexCli {
    fn works_in_project(&self) -> bool {
        true
    }
    fn provider(&self) -> String {
        or(&self.0.provider, "OpenAI, through Codex CLI").into()
    }
    fn run(&self, t: &Turn, cancel: &AtomicBool) -> Result<Reply, AdapterError> {
        let input = if t.session.is_some() {
            t.prompt.clone()
        } else {
            format!("{}\n\n{}", t.system, t.prompt)
        };
        let out = run_process(self.command(t), &input, t, cancel)?;
        parse_codex(&out)
    }
}

fn parse_codex(o: &Output) -> Result<Reply, AdapterError> {
    let mut r = Reply {
        cumulative: true,
        ..Default::default()
    };
    let (mut last, mut error, mut done) = (None, None, false);
    for v in o
        .stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
    {
        match v["type"].as_str().unwrap_or_default() {
            "thread.started" => r.session = v["thread_id"].as_str().map(String::from),
            "item.completed" if v["item"]["type"] == "agent_message" => {
                let text = v["item"]["text"].as_str().map(String::from);
                // Progress remarks have phase "commentary".
                if v["item"]["phase"] == "commentary" {
                    last = last.or(text);
                } else {
                    r.text = text.unwrap_or_default();
                }
            }
            "turn.completed" => {
                done = true;
                let n = |k: &str| v["usage"][k].as_u64().unwrap_or(0);
                r.usage = Usage {
                    input: n("input_tokens"),
                    cached: n("cached_input_tokens"),
                    output: n("output_tokens"),
                };
            }
            "error" => error = v["message"].as_str().map(String::from),
            "turn.failed" => error = v["error"]["message"].as_str().map(String::from),
            _ => {}
        }
    }
    if r.text.is_empty() {
        r.text = last.unwrap_or_default();
    }
    if done && o.ok && !r.text.is_empty() {
        return Ok(r);
    }
    match error {
        Some(e) => Err(AdapterError::Failed(clip(&e))),
        None => Err(o.failure("no rollout found")),
    }
}

// ---------------------------------------------------------------- any command

/// Prompt on stdin, answer on stdout, nothing remembered between turns.
pub struct CommandLine(pub CollabAgentConfig);

impl Adapter for CommandLine {
    fn provider(&self) -> String {
        or(
            &self.0.provider,
            self.0.command.first().map_or("?", |c| c.as_str()),
        )
        .into()
    }
    fn resumes(&self) -> bool {
        false
    }
    fn run(&self, t: &Turn, cancel: &AtomicBool) -> Result<Reply, AdapterError> {
        let Some((bin, args)) = self.0.command.split_first() else {
            return Err(AdapterError::Failed("no command configured".into()));
        };
        let mut cmd = Command::new(bin);
        cmd.args(args);
        let out = run_process(cmd, &format!("{}\n\n{}", t.system, t.prompt), t, cancel)?;
        let text = out.stdout.trim();
        if !out.ok || text.is_empty() {
            return Err(out.failure("\0"));
        }
        Ok(Reply {
            text: text.into(),
            ..Default::default()
        })
    }
}

// ---------------------------------------------------------------- by hand

pub struct Manual {
    pub name: String,
    pub provider: String,
}

impl Adapter for Manual {
    fn provider(&self) -> String {
        or(&self.provider, "whoever you paste it to").into()
    }
    fn resumes(&self) -> bool {
        true // the person pastes into the same chat
    }
    fn manual(&self) -> bool {
        true
    }
    fn run(&self, _: &Turn, _: &AtomicBool) -> Result<Reply, AdapterError> {
        Err(AdapterError::Failed(format!(
            "{} is not run by rma: /import its answer",
            self.name
        )))
    }
}

// ---------------------------------------------------------------- processes

#[derive(Debug, Default)]
struct Output {
    ok: bool,
    stdout: String,
    stderr: String,
}

impl Output {
    fn failure(&self, session_lost: &str) -> AdapterError {
        if self.stderr.contains(session_lost) {
            return AdapterError::SessionLost;
        }
        // Raw diagnostics may include credentials or the complete prompt.
        AdapterError::Failed(
            "no valid response (diagnostics [REDACTED]). Check CLI version, login and limits"
                .into(),
        )
    }
}

/// Errors are shown and stored: short, and without secrets.
fn clip(s: &str) -> String {
    let s = rma_core::redact::redact(s).0;
    let mut out: String = s.chars().take(500).collect();
    if out.len() < s.len() {
        out.push('…');
    }
    out
}

/// More than any answer; stops a runaway process from filling memory.
const MAX_OUTPUT: u64 = 16 * 1024 * 1024;

fn collect(mut r: impl Read + Send + 'static) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = r.by_ref().take(MAX_OUTPUT).read_to_end(&mut b);
        let _ = tx.send(String::from_utf8_lossy(&b).into_owned());
    });
    rx
}

fn stop(child: &mut Child) {
    // SIGTERM first: the CLIs close their session files and their own children.
    #[cfg(unix)]
    {
        let group = format!("-{}", child.id());
        let signal = |sig: &str| {
            Command::new("kill")
                .args([sig, "--", &group])
                .stderr(Stdio::null())
                .status()
        };
        let _ = signal("-TERM");
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(2) {
            if matches!(child.try_wait(), Ok(Some(_))) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = signal("-KILL");
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn run_process(
    mut cmd: Command,
    input: &str,
    t: &Turn,
    cancel: &AtomicBool,
) -> Result<Output, AdapterError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(AdapterError::Cancelled);
    }
    let name = cmd.get_program().to_string_lossy().into_owned();
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .current_dir(&t.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| AdapterError::Failed(format!("cannot run {name}: {e}")))?;
    let mut stdin = child.stdin.take().expect("piped");
    let input = input.to_string();
    // Own thread: a child that doesn't read must not block cancellation.
    std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let out = collect(child.stdout.take().expect("piped"));
    let err = collect(child.stderr.take().expect("piped"));
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {}
            Err(e) => return Err(AdapterError::Failed(format!("{name}: {e}"))),
        }
        if cancel.load(Ordering::SeqCst) {
            stop(&mut child);
            return Err(AdapterError::Cancelled);
        }
        if start.elapsed() >= t.timeout {
            stop(&mut child);
            return Err(AdapterError::TimedOut(t.timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    // A grandchild may keep the pipes open after the CLI is gone.
    let grace = Duration::from_secs(5);
    Ok(Output {
        ok: status.success(),
        stdout: out.recv_timeout(grace).unwrap_or_default(),
        stderr: err.recv_timeout(grace).unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(ok: bool, stdout: &str, stderr: &str) -> Output {
        Output {
            ok,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    // Shapes recorded from the real CLIs, 2026-12-29.
    #[test]
    fn claude_result() {
        let ok = r#"{"session_id":"s1","usage":{"input_tokens":2,"cache_creation_input_tokens":617,"cache_read_input_tokens":10,"output_tokens":5},"is_error":false,"subtype":"success","result":"ONE","type":"result"}"#;
        let want = Reply {
            text: "ONE".into(),
            session: Some("s1".into()),
            usage: Usage {
                input: 629,
                cached: 10,
                output: 5,
            },
            cumulative: false,
            denied: vec![],
        };
        assert_eq!(parse_claude(&out(true, ok, "")).unwrap(), want);
        assert_eq!(
            parse_claude(&out(true, &format!("[{{\"type\":\"system\"}},{ok}]"), "")).unwrap(),
            want
        );
        let lost = "No conversation found with session ID: 0000";
        assert_eq!(
            parse_claude(&out(false, "", lost)),
            Err(AdapterError::SessionLost)
        );
        let limit = r#"{"type":"result","is_error":true,"result":"usage limit reached"}"#;
        assert_eq!(
            parse_claude(&out(false, limit, "")),
            Err(AdapterError::Failed("usage limit reached".into()))
        );
    }

    #[test]
    fn codex_events() {
        let ok = concat!(
            r#"{"type":"thread.started","thread_id":"t1"}"#,
            "\n",
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"looking","phase":"commentary"}}"#,
            "\n",
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"ONE","phase":"final_answer"}}"#,
            "\n",
            r#"{"type":"turn.completed","usage":{"input_tokens":9515,"cached_input_tokens":6912,"output_tokens":5}}"#
        );
        let r = parse_codex(&out(true, ok, "WARNING: x")).unwrap();
        assert_eq!((r.text.as_str(), r.session.as_deref()), ("ONE", Some("t1")));
        assert_eq!((r.usage.input, r.cumulative), (9515, true));
        let failed = r#"{"type":"turn.failed","error":{"message":"model not supported"}}"#;
        assert_eq!(
            parse_codex(&out(false, failed, "")),
            Err(AdapterError::Failed("model not supported".into()))
        );
        let lost = "Error: thread/resume failed: no rollout found for thread id 0";
        assert_eq!(
            parse_codex(&out(false, "", lost)),
            Err(AdapterError::SessionLost)
        );
    }

    fn args(c: &Command) -> Vec<String> {
        c.get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn agents_get_no_tools_unless_allowed() {
        let mut t = Turn {
            system: "rules".into(),
            prompt: "PRIVATE".into(),
            session: None,
            cwd: ".".into(),
            timeout: Duration::from_secs(1),
        };
        let mut c = CollabAgentConfig {
            access: AgentAccess::None,
            ..Default::default()
        };
        let a = args(&ClaudeCode(c.clone()).command(&t));
        assert_eq!(a[a.iter().position(|x| x == "--tools").unwrap() + 1], "");
        assert!(a.contains(&"--safe-mode".to_string()));
        let x = args(&CodexCli(c.clone()).command(&t));
        assert!(x.contains(&"shell_tool".into()) && x.contains(&"code_mode_host".into()));
        assert!(x.contains(&"sandbox_mode=\"read-only\"".into()));
        // The conversation goes through stdin, never argv (visible in `ps`).
        assert!(!a.iter().chain(&x).any(|s| s.contains("PRIVATE")));

        c.access = AgentAccess::Read;
        t.session = Some("sid".into());
        let a = args(&ClaudeCode(c.clone()).command(&t));
        assert!(a.contains(&"Read,Grep,Glob".into()) && a.contains(&"sid".into()));
        let x = args(&CodexCli(c.clone()).command(&t));
        assert_eq!(&x[..2], ["exec", "resume"]);
        assert_eq!(&x[x.len() - 2..], ["sid", "-"]);
        assert!(!x.contains(&"shell_tool".into()));
        assert!(x.contains(&"sandbox_mode=\"read-only\"".into()));

        // Full: the user's own setup, but never past its permissions.
        c.access = AgentAccess::Full;
        let a = args(&ClaudeCode(c.clone()).command(&t));
        assert!(a.contains(&"acceptEdits".into()) && !a.contains(&"--safe-mode".into()));
        let x = args(&CodexCli(c).command(&t));
        assert!(x.contains(&"sandbox_mode=\"workspace-write\"".into()));
        assert!(!x.contains(&"--ignore-user-config".into()));
        assert!(!a.iter().chain(&x).any(|s| s.contains("bypass")));
    }
}
