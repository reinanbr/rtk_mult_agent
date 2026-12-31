//! How an agent is run. Every adapter uses the vendor's own CLI and its non-interactive
//! mode, or a person: no web sessions, cookies or private endpoints.
//!
//! Formats checked with Claude Code 2.1.358 and codex-cli 0.180.0
//! (docs/VERIFIED_ASSUMPTIONS.md §8).

use crate::message::Usage;
use crate::models::{self, Choice};
use rma_core::config::{AdapterKind, AgentAccess, CollabAgentConfig};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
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
    /// Permission rules of this conversation.
    pub allow: Vec<String>,
    /// Reading at most, whatever the agent's access.
    pub read_only: bool,
    /// Where Claude Code's permission questions go; `None`: nobody can answer them.
    pub asks: Option<PathBuf>,
    /// Codex's commands may use the network.
    pub network: bool,
    pub timeout: Duration,
    /// Model and effort chosen in this conversation, over the agent's config.
    pub choice: Choice,
    /// Temporary directory of the conversation, on disk: what the agent and its commands
    /// write there (builds, APKs, test files) stays out of `/tmp`, which may be in memory.
    pub tmp: Option<PathBuf>,
    /// Its CLI's session, as soon as the CLI names it: kept at once, so a turn cut off
    /// (the terminal closed) can be continued in the same session.
    pub started: Arc<std::sync::Mutex<Option<String>>>,
}

impl Turn {
    fn begun(&self, id: &str, live: Live) {
        if let Ok(mut g) = self.started.lock() {
            *g = Some(id.to_string());
        }
        // Empty: nothing to show, but the engine sees the session now.
        live(String::new());
    }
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
    /// Size of its CLI session now, if known. `usage` counts every request of the turn.
    pub context: Option<u64>,
    /// Tool calls it made.
    pub calls: u64,
    /// The model and effort it ran with, where its CLI tells.
    pub used: Choice,
    /// A command its sandbox kept from the network or local ports (`adb devices`).
    pub walled: Option<String>,
}

/// Output of a command that failed because the sandbox has no network: adb's server,
/// `flutter test`'s local socket, a download.
pub fn walled_off(output: &str) -> bool {
    let o = output;
    o.contains("could not install *smartsocket* listener")
        || o.contains("adb: failed to check server version")
        || o.contains("Network is unreachable")
        || o.contains("Temporary failure in name resolution")
        || o.contains("Could not resolve host")
        || (o.contains("Operation not permitted")
            && ["127.0.0.1", "socket", "Socket", "connect", "bind"]
                .iter()
                .any(|w| o.contains(w)))
}

/// Told what an agent is doing while it works ("Edit src/main.rs").
pub type Live<'a> = &'a dyn Fn(String);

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
    /// `run`, reporting tool calls as they happen where the CLI tells.
    fn run_live(
        &self,
        turn: &Turn,
        cancel: &AtomicBool,
        _live: Live,
    ) -> Result<Reply, AdapterError> {
        self.run(turn, cancel)
    }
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
    /// Model and effort: `over` (chosen in the conversation), then its config, then its
    /// CLI's own default for that model.
    fn choice(&self, over: &Choice) -> Choice {
        over.clone()
    }
}

fn access(c: &CollabAgentConfig, t: &Turn) -> AgentAccess {
    if t.read_only {
        c.access.min(AgentAccess::Read)
    } else {
        c.access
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

/// What `/allow` and `allow` call the network for Codex.
pub const NETWORK: &str = "network";

pub struct ClaudeCode(pub CollabAgentConfig);

impl ClaudeCode {
    fn command(&self, t: &Turn) -> Command {
        let c = &self.0;
        let access = access(c, t);
        let mut cmd = Command::new(or(&c.binary, "claude"));
        cmd.args(["-p", "--output-format", "stream-json", "--verbose"]);
        if access == AgentAccess::Full {
            // As the user runs it. Edits inside the project pass; anything else needs one
            // of the user's allow rules.
            cmd.args(["--permission-mode", "acceptEdits"])
                .args(["--append-system-prompt", &t.system]);
            let rules: Vec<_> = c
                .allow
                .iter()
                .chain(&t.allow)
                .filter(|r| *r != NETWORK)
                .collect();
            if !rules.is_empty() {
                // On top of the user's settings; their deny rules still win.
                let s = serde_json::json!({"permissions": {"allow": rules}});
                cmd.args(["--settings", &s.to_string()]);
            }
            if let Some(d) = &t.asks {
                let exe = std::env::current_exe().unwrap_or_default();
                // Linux says so when rma was updated while the chat is open.
                let exe = exe.to_string_lossy().replace(" (deleted)", "");
                let args = serde_json::json!(["mcp", "--ask", d]);
                let s = serde_json::json!({"mcpServers": {
                    crate::ask::SERVER: {"command": exe, "args": args}}});
                cmd.args(["--permission-prompt-tool", crate::ask::TOOL])
                    .args(["--mcp-config", &s.to_string()]);
            }
        } else {
            // --safe-mode: no hooks (rma's own included), plugins, skills or CLAUDE.md.
            cmd.args(["--safe-mode", "--strict-mcp-config"])
                .args(["--permission-mode", "dontAsk"])
                .args(["--system-prompt", &t.system, "--tools"])
                .arg(match access {
                    AgentAccess::Read => "Read,Grep,Glob",
                    _ => "",
                });
        }
        let pick = t.choice.over(&Choice::new(&c.model, &c.effort));
        if !pick.model.is_empty() {
            cmd.args(["--model", &pick.model]);
        }
        if !pick.effort.is_empty() {
            cmd.args(["--effort", &pick.effort]);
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
    fn choice(&self, over: &Choice) -> Choice {
        let c = &self.0;
        let dir = (!c.account.is_empty() && c.account != rma_core::peers::DEFAULT_ACCOUNT)
            .then(|| rma_core::paths::accounts_dir().join(&c.account));
        let set = over.over(&Choice::new(&c.model, &c.effort));
        set.over(&models::claude_default(dir.as_deref(), &set.model))
    }
    fn run(&self, t: &Turn, cancel: &AtomicBool) -> Result<Reply, AdapterError> {
        self.run_live(t, cancel, &|_| {})
    }
    fn run_live(&self, t: &Turn, cancel: &AtomicBool, live: Live) -> Result<Reply, AdapterError> {
        let (mut context, mut calls, mut model) = (None, 0, None);
        let out = run_process(self.command(t), &t.prompt, t, cancel, &mut |l| {
            let Ok(v) = serde_json::from_str::<Value>(l) else {
                return true;
            };
            if v["type"] == "system" && v["subtype"] == "init" {
                model = v["model"].as_str().map(String::from);
                if let Some(id) = v["session_id"].as_str() {
                    t.begun(id, live);
                }
            }
            // Subagents have a context of their own.
            if v["type"] == "assistant" && v["parent_tool_use_id"].is_null() {
                let u = &v["message"]["usage"];
                let n = |k: &str| u[k].as_u64().unwrap_or(0);
                context = Some(
                    n("input_tokens")
                        + n("cache_creation_input_tokens")
                        + n("cache_read_input_tokens"),
                )
                .filter(|n| *n > 0)
                .or(context);
                for c in v["message"]["content"].as_array().into_iter().flatten() {
                    if c["type"] == "tool_use" {
                        calls += 1;
                        let name = c["name"].as_str().unwrap_or("tool");
                        live(activity(name, tool_target(&c["input"]), t));
                    }
                }
            }
            // Tool results can be large and the final line has all we need.
            v.is_array() || v["type"] == "result"
        })?;
        let mut r = parse_claude(&out)?;
        (r.context, r.calls) = (context, calls);
        // It says the model, not the effort: that is what was asked for.
        let asked = self.choice(&t.choice);
        r.used = Choice::new(model.as_deref().unwrap_or(&asked.model), &asked.effort);
        Ok(r)
    }
}

fn parse_claude(o: &Output) -> Result<Reply, AdapterError> {
    // With `--verbose` in the user's settings the result is the last item of an array.
    let whole = serde_json::from_str::<Value>(o.stdout.trim()).ok();
    let v: Option<Value> = whole
        .or_else(|| {
            let mut lines = o.stdout.lines().rev();
            lines.find_map(|l| serde_json::from_str(l).ok())
        })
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
                let what = tool_target(&d["tool_input"]);
                clip(&format!(
                    "{}({what})",
                    d["tool_name"].as_str().unwrap_or("tool")
                ))
            })
            .collect(),
        ..Default::default()
    })
}

/// What a tool call is about, from its input.
fn tool_target(input: &Value) -> &str {
    [
        "command",
        "file_path",
        "notebook_path",
        "pattern",
        "url",
        "query",
        "path",
        "description",
    ]
    .iter()
    .find_map(|k| input[*k].as_str())
    .unwrap_or_default()
}

/// One line for the user, without secrets, paths relative to the project.
fn activity(verb: &str, what: &str, t: &Turn) -> String {
    let cwd = format!("{}{}", t.cwd.display(), std::path::MAIN_SEPARATOR);
    let what = rma_core::redact::redact(&what.replace(&cwd, "")).0;
    let words = what.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut s: String = words.chars().take(160).collect();
    if s.len() < words.len() {
        s.push('…');
    }
    format!("{verb} {s}").trim().to_string()
}

// ---------------------------------------------------------------- Codex CLI

pub struct CodexCli(pub CollabAgentConfig);

impl CodexCli {
    fn command(&self, t: &Turn) -> Command {
        let c = &self.0;
        let access = access(c, t);
        let mut cmd = Command::new(or(&c.binary, "codex"));
        cmd.arg("exec");
        if t.session.is_some() {
            cmd.arg("resume");
        }
        // `resume` has no --sandbox; the config key works for both.
        cmd.args(["--json", "--skip-git-repo-check"])
            .args(["-c", "approval_policy=\"never\""])
            .arg("-c")
            .arg(match access {
                AgentAccess::Full => "sandbox_mode=\"workspace-write\"",
                _ => "sandbox_mode=\"read-only\"",
            });
        if access == AgentAccess::Full && (t.network || c.allow.iter().any(|r| r == NETWORK)) {
            cmd.args(["-c", "sandbox_workspace_write.network_access=true"]);
        }
        if access == AgentAccess::Full {
            // Builds write to their tools' caches, outside the project: without these
            // `flutter test`, `cargo build` or `gradle` fail in the sandbox.
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let roots = tool_caches(home.as_deref(), &which_dirs("flutter"));
            if !roots.is_empty() {
                let list: Vec<String> = roots.iter().map(|p| p.display().to_string()).collect();
                let list = serde_json::to_string(&list).unwrap_or_default();
                cmd.arg("-c")
                    .arg(format!("sandbox_workspace_write.writable_roots={list}"));
            }
        } else {
            Self::isolate(&mut cmd, access);
        }
        let pick = t.choice.over(&Choice::new(&c.model, &c.effort));
        if !pick.model.is_empty() {
            cmd.args(["--model", &pick.model]);
        }
        if !pick.effort.is_empty() {
            cmd.args(["--effort", &pick.effort]);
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
    fn choice(&self, over: &Choice) -> Choice {
        let c = &self.0;
        let set = over.over(&Choice::new(&c.model, &c.effort));
        set.over(&models::codex_default(&set.model))
    }
    fn run(&self, t: &Turn, cancel: &AtomicBool) -> Result<Reply, AdapterError> {
        self.run_live(t, cancel, &|_| {})
    }
    fn run_live(&self, t: &Turn, cancel: &AtomicBool, live: Live) -> Result<Reply, AdapterError> {
        let input = if t.session.is_some() {
            t.prompt.clone()
        } else {
            format!("{}\n\n{}", t.system, t.prompt)
        };
        let mut calls = 0;
        let mut walled = None;
        let absent = sandbox_mounts(&t.cwd, t.tmp.as_deref());
        let out = run_process(self.command(t), &input, t, cancel, &mut |l| {
            let Ok(v) = serde_json::from_str::<Value>(l) else {
                return true;
            };
            let i = &v["item"];
            match (
                v["type"].as_str().unwrap_or_default(),
                i["type"].as_str().unwrap_or_default(),
            ) {
                ("item.started", "command_execution") => {
                    calls += 1;
                    let c = i["command"].as_str().unwrap_or_default();
                    // `/bin/bash -lc "…"`: the shell is noise.
                    let c = c.split_once(" -lc ").map_or(c, |(_, c)| c);
                    live(activity("Run", c.trim_matches(['"', '\'']), t));
                }
                ("thread.started", _) => {
                    if let Some(id) = v["thread_id"].as_str() {
                        t.begun(id, live);
                    }
                    return true;
                }
                ("item.completed", "command_execution") => {
                    let out = i["aggregated_output"].as_str().unwrap_or_default();
                    if walled.is_none() && !t.network && walled_off(out) {
                        let c = i["command"].as_str().unwrap_or_default();
                        let c = c.split_once(" -lc ").map_or(c, |(_, c)| c);
                        walled = Some(c.trim_matches(['"', '\'']).to_string());
                    }
                    return false;
                }
                ("item.completed", "file_change") => {
                    calls += 1;
                    let files: Vec<_> = i["changes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|c| c["path"].as_str())
                        .collect();
                    live(activity("Edit", &files.join(", "), t));
                }
                ("item.completed", "web_search") => {
                    calls += 1;
                    live(activity("Search", tool_target(i), t));
                }
                ("item.completed", "agent_message") => {
                    if i["phase"] == "commentary" {
                        live(activity("", i["text"].as_str().unwrap_or_default(), t));
                    }
                    return true;
                }
                (kind, _) => return !kind.starts_with("item."),
            }
            false
        });
        if out.is_err() {
            // Only empty ones: `remove_dir` refuses the rest.
            for d in absent {
                let _ = std::fs::remove_dir(d);
            }
        }
        let mut r = parse_codex(&out?)?;
        r.calls = calls;
        r.walled = walled;
        let asked = self.choice(&t.choice);
        r.used = r
            .session
            .as_deref()
            .map(models::codex_used)
            .unwrap_or_default()
            .over(&asked);
        Ok(r)
    }
}

/// Folders Codex's sandbox creates in the project and the temporary directory to protect
/// them, and leaves behind when it is stopped during a command (0.180.0, whatever the
/// signal). An empty `.git` would confuse git. Those that don't exist yet.
/// Where `bin` is found on PATH: each directory holding it, links followed.
fn which_dirs(bin: &str) -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .map(|d| d.join(bin))
        .filter(|f| f.is_file())
        .filter_map(|f| std::fs::canonicalize(f).ok())
        .filter_map(|f| f.parent().map(Path::to_path_buf))
        .collect()
}

/// The caches build tools write to that exist here: Dart and Flutter, Gradle and Android,
/// Cargo, Go, npm, and `~/.cache`. `flutter_bins`: where `flutter` is, for its SDK's cache.
fn tool_caches(home: Option<&Path>, flutter_bins: &[PathBuf]) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = vec![];
    if let Some(h) = home {
        for d in [
            ".pub-cache",
            ".dart-tool",
            ".dartServer",
            ".flutter",
            ".config/flutter",
            ".gradle",
            ".android",
            ".cargo/registry",
            ".cargo/git",
            "go/pkg",
            ".npm",
            ".cache",
            // rtk's history, for `rma gain` to match what it saved under Codex.
            ".local/share/rtk",
            // Flutter from snap keeps its SDK here.
            "snap/flutter/common",
        ] {
            v.push(h.join(d));
        }
    }
    if let Some(r) = std::env::var_os("FLUTTER_ROOT") {
        v.push(PathBuf::from(r).join("bin/cache"));
    }
    for b in flutter_bins {
        // <sdk>/bin/flutter; snap's /snap/bin/flutter is a launcher, not the SDK.
        if b.ends_with("bin") && !b.starts_with("/snap") && !b.starts_with("/usr") {
            v.push(b.join("cache"));
        }
    }
    v.retain(|p| p.is_dir());
    v.sort();
    v.dedup();
    v
}

fn sandbox_mounts(cwd: &Path, tmp: Option<&Path>) -> Vec<PathBuf> {
    let tmp = tmp.map_or_else(std::env::temp_dir, Path::to_path_buf);
    [cwd.to_path_buf(), tmp]
        .iter()
        .flat_map(|d| [".git", ".agents", ".codex", ".aws"].map(|n| d.join(n)))
        .filter(|p| p.symlink_metadata().is_err())
        .collect()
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
        let input = format!("{}\n\n{}", t.system, t.prompt);
        let out = run_process(cmd, &input, t, cancel, &mut |_| true)?;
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

/// Set for the agents rma runs, and so for the MCP servers they start.
pub const INSIDE: &str = "RMA_CHAT_AGENT";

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

/// Lines as they come. One without an end is cut at `MAX_OUTPUT`.
fn lines(r: impl Read + Send + 'static) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut r = BufReader::new(r);
        loop {
            let mut b = Vec::new();
            match r.by_ref().take(MAX_OUTPUT).read_until(b'\n', &mut b) {
                Ok(n) if n > 0 => {}
                _ => return,
            }
            if tx.send(String::from_utf8_lossy(&b).into_owned()).is_err() {
                return;
            }
        }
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
    // Sees each line of stdout; false: not needed for the result.
    on_line: &mut dyn FnMut(&str) -> bool,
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
    // In a group of its own, the agent would not hear its terminal close: it would go on
    // working unseen with its answer lost. It stops when rma does.
    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    {
        use rustix::process::{set_parent_process_death_signal, Signal};
        use std::os::unix::process::CommandExt;
        // SAFETY: between fork and exec the closure makes one system call (prctl), which
        // is async-signal-safe, and allocates nothing.
        unsafe {
            cmd.pre_exec(|| {
                set_parent_process_death_signal(Some(Signal::TERM)).map_err(std::io::Error::from)
            });
        }
    }
    if let Some(d) = &t.tmp {
        if std::fs::create_dir_all(d).is_ok() {
            for k in ["TMPDIR", "TMP", "TEMP", "CLAUDE_CODE_TMPDIR"] {
                cmd.env(k, d);
            }
        }
    }
    let mut child = cmd
        .env(INSIDE, "1")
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
    let out = lines(child.stdout.take().expect("piped"));
    let mut stdout = String::new();
    let mut take = |l: String| {
        if on_line(&l) && ((stdout.len() + l.len()) as u64) < MAX_OUTPUT {
            stdout.push_str(&l);
        }
    };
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
        if let Ok(l) = out.recv_timeout(Duration::from_millis(25)) {
            take(l);
            out.try_iter().for_each(&mut take);
        } else {
            // Returns at once when stdout is closed but the process still runs.
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    // A grandchild may keep the pipes open after the CLI is gone.
    let grace = Duration::from_secs(5);
    let end = Instant::now() + grace;
    while let Ok(l) = out.recv_timeout(end.saturating_duration_since(Instant::now())) {
        take(l);
    }
    Ok(Output {
        ok: status.success(),
        stdout,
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
            ..Default::default()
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
            allow: vec![],
            read_only: false,
            system: "rules".into(),
            prompt: "PRIVATE".into(),
            session: None,
            cwd: ".".into(),
            timeout: Duration::from_secs(1),
            choice: Default::default(),
            tmp: None,
            started: Default::default(),
            asks: None,
            network: false,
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

    #[test]
    fn a_sandbox_without_network_is_told_from_other_failures() {
        // Seen with codex-cli 0.180.0 on adb and `flutter test`.
        for walled in [
            "* daemon not running; starting now at tcp:5037\ncould not install *smartsocket* listener: Operation not permitted\n* failed to start daemon\nadb: failed to check server version: cannot connect to daemon",
            "SocketException: Failed to create server socket (OS Error: Operation not permitted, errno = 1), address = 127.0.0.1, port = 0",
            "curl: (6) Could not resolve host: pub.dev",
        ] {
            assert!(walled_off(walled), "{walled}");
        }
        for other in [
            "rm: cannot remove 'x': Operation not permitted",
            "error: no devices/emulators found",
            "test failed",
        ] {
            assert!(!walled_off(other), "{other}");
        }
    }

    #[test]
    fn the_conversations_model_and_effort_win_over_the_config() {
        let mut t = Turn {
            system: String::new(),
            prompt: String::new(),
            session: None,
            cwd: PathBuf::new(),
            allow: vec![],
            read_only: false,
            asks: None,
            network: false,
            timeout: Duration::from_secs(1),
            choice: Default::default(),
            tmp: None,
            started: Default::default(),
        };
        let conf = CollabAgentConfig {
            model: "opus".into(),
            effort: "medium".into(),
            ..Default::default()
        };
        let after = |a: &[String], f: &str| a.iter().position(|x| x == f).map(|i| a[i + 1].clone());
        for cmd in [
            ClaudeCode(conf.clone()).command(&t),
            CodexCli(conf.clone()).command(&t),
        ] {
            let a = args(&cmd);
            assert_eq!(
                (after(&a, "--model"), after(&a, "--effort")),
                (Some("opus".into()), Some("medium".into()))
            );
        }
        t.choice = Choice::new("sonnet", "max");
        for cmd in [
            ClaudeCode(conf.clone()).command(&t),
            CodexCli(conf.clone()).command(&t),
        ] {
            let a = args(&cmd);
            assert_eq!(
                (after(&a, "--model"), after(&a, "--effort")),
                (Some("sonnet".into()), Some("max".into()))
            );
        }
        // Nothing chosen anywhere: the CLI decides, nothing is passed.
        t.choice = Choice::default();
        let a = args(&ClaudeCode(CollabAgentConfig::default()).command(&t));
        assert!(!a.contains(&"--model".into()) && !a.contains(&"--effort".into()));
    }

    #[test]
    fn permission_questions_and_network_are_passed_on_only_with_full_access() {
        let mut t = Turn {
            system: String::new(),
            prompt: String::new(),
            session: None,
            cwd: PathBuf::new(),
            allow: vec!["Bash(go *)".into()],
            read_only: false,
            asks: Some("/x/asks".into()),
            network: true,
            timeout: Duration::from_secs(1),
            choice: Default::default(),
            tmp: None,
            started: Default::default(),
        };
        let args = |c: Command| format!("{:?}", c.get_args().collect::<Vec<_>>());
        let conf = CollabAgentConfig {
            allow: vec![NETWORK.into()],
            ..Default::default()
        };
        let claude = args(ClaudeCode(conf.clone()).command(&t));
        assert!(claude.contains("--permission-prompt-tool") && claude.contains("/x/asks"));
        assert!(!claude.contains(NETWORK), "{claude}");
        assert!(args(CodexCli(conf.clone()).command(&t)).contains("network_access=true"));
        let home = tempfile::tempdir().unwrap();
        let sdk = home.path().join("flutter/bin");
        for d in [".pub-cache", ".gradle", "flutter/bin/cache"] {
            std::fs::create_dir_all(home.path().join(d)).unwrap();
        }
        assert_eq!(
            tool_caches(Some(home.path()), &[sdk.clone(), "/snap/bin".into()]),
            [
                home.path().join(".gradle"),
                home.path().join(".pub-cache"),
                sdk.join("cache")
            ]
        );
        t.read_only = true;
        assert!(!args(ClaudeCode(conf.clone()).command(&t)).contains("--permission-prompt-tool"));
        assert!(!args(CodexCli(conf).command(&t)).contains("network_access"));
    }
}
