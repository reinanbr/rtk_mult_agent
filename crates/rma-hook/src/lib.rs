//! Hook entry points for Claude Code and Codex.
//!
//! - `PreToolUse` Bash: run the matching RTK hook on the same stdin. If RTK rewrote the command,
//!   allowed it (or left the decision to the host) and the result is a simple cacheable
//!   read-only command, wrap it as `rma exec … -- <rtk command>` (the cache lives in
//!   `rma exec`, see docs/ARCHITECTURE.md §1). Codex accepts only explicitly allowed rewrites.
//!   Commands that may write register as writers for their repo.
//! - `PostToolUse` / `PostToolUseFailure` Bash: ledger + end of the write window.
//! - `Edit` / `Write` / `NotebookEdit`: open and close a write window (no epoch bump: the
//!   cache key already sees their effect on files).
//! - `PreCompact`, `SessionStart` (compact/clear/resume/fork): agents may have lost what
//!   they saw, so same-agent pointers are reset.
//! - `Read` (only with `cache.read_dedup`): F1b, same-agent unchanged re-read → deny with a
//!   short notice, once.
//!
//! Everything fails open: no daemon, a broken payload, a missing or slow rtk — the agent's
//! command still runs, at worst without RTK's rewrite or without caching.

pub mod checkpoint;
pub mod daemon;
pub mod exec;
pub mod permissions;
pub mod rtk;

use rma_core::budget::Level;
use rma_core::cmdline;
use rma_core::config::{AutoModeRewrites, CacheConfig, HardAction, MapInject};
use rma_core::protocol::{
    now_ms, BudgetQuery, BudgetStatus, LedgerPost, LedgerPre, Op, ReadEvent, ReadReply, Response,
    WriterEvent,
};
use rma_core::{Config, HookPayload};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// What the hook process writes and its exit code.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct HookOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub code: i32,
}

/// Where hook events go. The real one is the daemon; tests record them.
pub trait Sink {
    /// Send and return the response (None = no daemon / error: fail open).
    fn send(&self, op: Op) -> Option<Response>;
}

/// Everything about the environment the hook needs, so tests can control it.
pub struct Ctx<'a> {
    pub cfg: &'a Config,
    pub sink: &'a dyn Sink,
    /// The `rma` binary to put in wrapped commands.
    pub rma_bin: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Host {
    Claude,
    Codex,
}

pub fn handle(stdin: &[u8], ctx: &Ctx) -> HookOutput {
    handle_for(Host::Claude, stdin, ctx)
}

/// The CLI selects the protocol. Payload agent_type identifies subagents, not the host.
pub fn handle_codex(stdin: &[u8], ctx: &Ctx) -> HookOutput {
    handle_for(Host::Codex, stdin, ctx)
}

fn handle_for(host: Host, stdin: &[u8], ctx: &Ctx) -> HookOutput {
    let Ok(p) = HookPayload::parse(stdin) else {
        // Unparseable payload: let RTK decide, exactly as if we weren't installed.
        return passthrough(host, stdin, ctx.cfg).0;
    };
    if ctx.cfg.checkpoint.enabled
        && matches!(
            p.event(),
            "UserPromptSubmit" | "Stop" | "SubagentStop" | "PreCompact" | "SessionEnd"
        )
    {
        // Best effort, silent: a failed copy must never affect the agent.
        let _ = checkpoint::on_event(&p, &ctx.cfg.checkpoint.dir, now_ms());
    }
    let out = route(host, stdin, &p, ctx);
    match p.event() {
        "UserPromptSubmit" | "PostToolUse" | "PostToolUseFailure" => with_inbox(out, &p, ctx),
        _ => out,
    }
}

fn route(host: Host, stdin: &[u8], p: &HookPayload, ctx: &Ctx) -> HookOutput {
    match (p.event(), p.tool()) {
        ("PreToolUse", "Bash") => {
            let b = budget(p, ctx, false);
            if let Some(deny) = hard_deny(&b, ctx) {
                return deny;
            }
            pre_bash(host, stdin, p, ctx)
        }
        ("PostToolUse" | "PostToolUseFailure", "Bash") => {
            post_bash(p, ctx);
            post_budget(p, ctx)
        }
        ("PreToolUse", "Edit" | "Write" | "NotebookEdit") => {
            if let Some(w) = edit_writer(p) {
                ctx.sink.send(Op::WriterBegin(w));
            }
            HookOutput::default()
        }
        ("PostToolUse" | "PostToolUseFailure", "Edit" | "Write" | "NotebookEdit") => {
            if let Some(w) = edit_writer(p) {
                ctx.sink.send(Op::WriterEnd(w));
            }
            HookOutput::default()
        }
        ("PreToolUse", "Read") => {
            let b = budget(p, ctx, false);
            if let Some(deny) = hard_deny(&b, ctx) {
                return deny;
            }
            // Adaptive intensity: past a soft limit, read dedup is on for this agent.
            if ctx.cfg.cache.read_dedup || b.level >= Level::Soft {
                pre_read(p, ctx)
            } else {
                HookOutput::default()
            }
        }
        ("PostToolUse" | "PostToolUseFailure", "Read") => {
            if ctx.cfg.cache.read_dedup || ctx.cfg.budgets.any() {
                if let Some(r) = read_event(p).filter(|_| p.event() == "PostToolUse") {
                    ctx.sink.send(Op::ReadDelivered(r));
                }
            }
            ledger_post(p, ctx, None);
            post_budget(p, ctx)
        }
        ("PreCompact", _) => {
            compacted(p, ctx);
            HookOutput::default()
        }
        ("SessionStart", _) => {
            if matches!(
                p.source.as_deref(),
                Some("compact" | "clear" | "resume" | "fork")
            ) {
                compacted(p, ctx);
            }
            start_context(p, ctx, "SessionStart", ctx.cfg.map.inject == MapInject::All)
        }
        ("SubagentStart", _) => start_context(
            p,
            ctx,
            "SubagentStart",
            ctx.cfg.map.inject != MapInject::Off,
        ),
        ("SubagentStop", _) => subagent_stop(p, ctx),
        ("PreToolUse", "SubagentHandback") => handback(p, ctx),
        _ => HookOutput::default(),
    }
}

/// Marker of a Claude Code process whose `rma mcp --peers` server is running: the hook
/// only asks the daemon for messages when it exists (one `stat` otherwise).
pub fn peer_marker(pid: u32) -> PathBuf {
    rma_core::paths::runtime_dir()
        .join("peers")
        .join(pid.to_string())
}

/// Messages other sessions sent to this one, as added context for the main agent.
fn with_inbox(out: HookOutput, p: &HookPayload, ctx: &Ctx) -> HookOutput {
    if !ctx.cfg.peers.enabled || p.agent_id.is_some() || out.code != 0 {
        return out;
    }
    match rma_core::peers::claude_pid(None).filter(|&pid| peer_marker(pid).exists()) {
        Some(pid) => inbox_for(out, p, ctx, pid),
        None => out,
    }
}

/// [`with_inbox`] once the peer is known.
pub fn inbox_for(out: HookOutput, p: &HookPayload, ctx: &Ctx, pid: u32) -> HookOutput {
    // Only fetch (which marks messages delivered) when the output can carry them.
    let mut v: Value = if out.stdout.is_empty() {
        serde_json::json!({})
    } else {
        match serde_json::from_slice(&out.stdout) {
            Ok(v @ Value::Object(_)) => v,
            _ => return out,
        }
    };
    let msgs: Vec<rma_core::protocol::Msg> = ctx
        .sink
        .send(Op::MsgFetch { pid })
        .filter(|r| r.ok)
        .and_then(|r| serde_json::from_value(r.data).ok())
        .unwrap_or_default();
    if msgs.is_empty() {
        return out;
    }
    add_context(&mut v, p.event(), &rma_core::peers::format_inbox(&msgs));
    HookOutput {
        stdout: serde_json::to_vec(&v).unwrap_or_default(),
        ..out
    }
}

/// Appends `text` to `hookSpecificOutput.additionalContext` of a hook's JSON output.
pub fn add_context(v: &mut Value, event: &str, text: &str) {
    let hso = &mut v["hookSpecificOutput"];
    if !hso.is_object() {
        *hso = serde_json::json!({});
    }
    if hso.get("hookEventName").is_none() {
        hso["hookEventName"] = Value::from(event);
    }
    let joined = match hso.get("additionalContext").and_then(Value::as_str) {
        Some(prev) if !prev.is_empty() => format!("{prev}\n{text}"),
        _ => text.to_string(),
    };
    hso["additionalContext"] = Value::from(joined);
}

fn json_out(v: Value) -> HookOutput {
    HookOutput {
        stdout: serde_json::to_vec(&v).unwrap_or_default(),
        ..Default::default()
    }
}

/// Main agent: what the notes ask for (see [`rma_core::config::GuidanceConfig`]).
pub const MAIN_GUIDANCE: &str = "[rma] Every turn re-sends your whole context: batch \
independent read-only commands into one call. Answer directly, no recap.";

/// Subagents: their final report stays in the caller's context for the rest of the session.
pub const SUBAGENT_GUIDANCE: &str = "[rma] Your report stays in the caller's context: give \
only findings (file:line, short excerpts), no recap. Every turn re-sends your whole context: \
batch independent read-only commands into one call.";

/// Context for a starting agent: guidance, then the repo map (if injected) or a one-line
/// orientation. Capped below Claude Code's 10,000-char limit for injected context.
fn start_context(p: &HookPayload, ctx: &Ctx, event: &str, with_map: bool) -> HookOutput {
    let g = &ctx.cfg.guidance;
    let mut parts: Vec<String> = Vec::new();
    if g.enabled {
        if event == "SubagentStart" {
            parts.push(SUBAGENT_GUIDANCE.to_string());
        } else if g.main {
            parts.push(MAIN_GUIDANCE.to_string());
        }
    }
    let root = p
        .cwd
        .as_deref()
        .and_then(|c| rma_core::cachekey::find_repo_root_fast(Path::new(c)));
    if let Some(root) = root {
        let room = 9_500usize.saturating_sub(parts.iter().map(|t| t.len() + 1).sum());
        let map = with_map.then(|| map_text(&root, ctx, room)).flatten();
        match map {
            Some(m) => parts.push(m),
            None if g.orientation => parts.extend(rma_map::orientation(&root, 400.min(room))),
            None => {}
        }
    }
    if parts.is_empty() {
        return HookOutput::default();
    }
    json_out(serde_json::json!({
        "hookSpecificOutput": { "hookEventName": event, "additionalContext": parts.join("\n") }
    }))
}

/// F5: the shared repo map, with the related repos (M7) when they fit.
fn map_text(root: &Path, ctx: &Ctx, room: usize) -> Option<String> {
    let maps = rma_core::paths::maps_dir();
    let max = ctx.cfg.map.max_chars.min(room);
    // M7: name the repos this one depends on, so their API maps can be asked for.
    let related = rma_map::related::summary(&rma_map::related::detect(root, &ctx.cfg.map.related));
    let (m, _) =
        rma_map::build_shared(root, max.saturating_sub(related.len()).max(500), &maps).ok()?;
    let mut text = m.text;
    if text.len() + related.len() <= max {
        text.push_str(&related);
    }
    Some(text)
}

/// F4: a long final report is sent back once with a request to compress it.
fn subagent_stop(p: &HookPayload, ctx: &Ctx) -> HookOutput {
    let report = p.last_assistant_message.as_deref().unwrap_or("");
    match rma_handoff::check(
        &ctx.cfg.handoff,
        report,
        p.stop_hook_active.unwrap_or(false),
    ) {
        Some(reason) => json_out(serde_json::json!({ "decision": "block", "reason": reason })),
        None => HookOutput::default(),
    }
}

/// F4 for `SubagentHandback` (auto mode): deny an over-long handback once per agent.
/// Without the daemon we can't remember the first denial, so we let it through.
fn handback(p: &HookPayload, ctx: &Ctx) -> HookOutput {
    let msg = p
        .tool_input
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("");
    let Some(reason) = rma_handoff::check(&ctx.cfg.handoff, msg, false) else {
        return HookOutput::default();
    };
    let agent = p.agent();
    let first = ctx
        .sink
        .send(Op::Once {
            key: format!("handback\0{}\0{}", agent.session_id, agent.agent),
        })
        .filter(|r| r.ok)
        .and_then(|r| r.data.as_bool())
        .unwrap_or(false);
    if !first {
        return HookOutput::default();
    }
    json_out(serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        }
    }))
}

fn compacted(p: &HookPayload, ctx: &Ctx) {
    if let Some(s) = &p.session_id {
        ctx.sink.send(Op::Compacted {
            session_id: s.clone(),
        });
    }
}

/// Validate before accounting for the rewrite or opening a writer window.
/// Codex rejects an undecided rewrite. Leave the original command to its normal
/// approval flow. An explicit ask cannot be honored by Codex PreToolUse, so block
/// that call instead of silently skipping the requested review.
fn codex_output(stdout: Vec<u8>) -> Vec<u8> {
    let Ok(mut v) = serde_json::from_slice::<Value>(&stdout) else {
        return stdout;
    };
    let Some(h) = v
        .get_mut("hookSpecificOutput")
        .and_then(Value::as_object_mut)
    else {
        return stdout;
    };
    let valid = h
        .get("updatedInput")
        .and_then(|u| u.get("command"))
        .is_some_and(Value::is_string);
    match h.get("permissionDecision").and_then(Value::as_str) {
        Some("allow") if valid => return stdout,
        Some("deny") => {}
        Some("ask") => {
            h.insert("permissionDecision".into(), "deny".into());
            h.entry("permissionDecisionReason")
                .or_insert_with(|| "Approval required: Codex PreToolUse cannot prompt.".into());
        }
        _ => {
            h.remove("permissionDecision");
            h.remove("permissionDecisionReason");
        }
    }
    h.remove("updatedInput");
    serde_json::to_vec(&v).unwrap_or_default()
}

fn passthrough(host: Host, stdin: &[u8], cfg: &Config) -> (HookOutput, bool) {
    let timeout = Duration::from_millis(cfg.rtk.hook_timeout_ms);
    match rtk::run_for(host, &cfg.rtk.binary, stdin, timeout) {
        Ok(rtk::RtkRun::Done(c)) => (
            HookOutput {
                stdout: if host == Host::Codex {
                    codex_output(c.stdout)
                } else {
                    c.stdout
                },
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

/// Canonical repo root containing `dir` (no git spawn: hot path).
pub fn repo_of(dir: &Path) -> Option<String> {
    let root = rma_core::cachekey::find_repo_root_fast(dir)?;
    Some(root.canonicalize().unwrap_or(root).display().to_string())
}

fn edit_writer(p: &HookPayload) -> Option<WriterEvent> {
    let file = p.tool_input.get("file_path").and_then(Value::as_str)?;
    let dir = Path::new(file).parent()?;
    // The file's directory may not exist yet (Write creates it): walk up to one that does.
    let existing = dir.ancestors().find(|d| d.exists())?;
    let agent = p.agent();
    Some(WriterEvent {
        repo: repo_of(existing)?,
        session_id: agent.session_id,
        agent: agent.agent,
        tool_use_id: p.tool_use_id.clone().unwrap_or_default(),
        kind: "edit".into(),
        background: false,
    })
}

/// Our own wrapper (`<path>/rma exec …`), which only runs read-only commands.
pub fn is_our_exec(cmd: &str) -> bool {
    let parsed = cmdline::parse(cmd);
    parsed.single_simple().is_some_and(|s| {
        s.words.len() >= 2
            && matches!(cmdline::basename(&s.words[0]), "rma" | "rtk_mult_agent")
            && s.words[1] == "exec"
    })
}

fn bash_writer(p: &HookPayload, cmd: &str) -> Option<WriterEvent> {
    let cwd = p.cwd.as_deref()?;
    let agent = p.agent();
    let read_only = cmdline::is_read_only_unwrapped(&cmdline::parse(cmd));
    Some(WriterEvent {
        repo: repo_of(Path::new(cwd))?,
        session_id: agent.session_id,
        agent: agent.agent,
        tool_use_id: p.tool_use_id.clone().unwrap_or_default(),
        // A read-only command still closes any window, but doesn't bump the epoch.
        kind: if read_only { "read" } else { "bash" }.into(),
        background: p.run_in_background(),
    })
}

/// POSIX single-quote a word if needed.
fn shq(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@+,%".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// `rma exec` invocation for a cacheable command. The command text is appended verbatim
/// so the shell expands it exactly as it would have (globs, `$VAR`, quotes).
pub fn wrap(rma_bin: &Path, p: &HookPayload, final_cmd: &str) -> String {
    format!("{}{final_cmd}", wrap_prefix(rma_bin, p, false))
}

/// Insert `rma exec … --` before each wrap point of `line` (see `cmdline::wrap_points`).
pub fn wrap_line(
    rma_bin: &Path,
    p: &HookPayload,
    line: &str,
    points: &[cmdline::WrapPoint],
) -> String {
    let mut out = line.to_string();
    for w in points.iter().rev() {
        out.insert_str(w.start, &wrap_prefix(rma_bin, p, w.piped));
    }
    out
}

fn wrap_prefix(rma_bin: &Path, p: &HookPayload, piped: bool) -> String {
    let agent = p.agent();
    let mut w = format!(
        "{} exec --session {} --agent {} --tool-use {}",
        shq(&rma_bin.display().to_string()),
        shq(&agent.session_id),
        shq(&agent.agent),
        shq(p.tool_use_id.as_deref().unwrap_or("")),
    );
    if let Some(t) = &p.agent_type {
        w.push_str(&format!(" --agent-type {}", shq(t)));
    }
    if piped {
        w.push_str(" --piped");
    }
    w.push_str(" -- ");
    w
}

/// Decide whether RTK's rewrite can be wrapped: the new hook stdout, or why not (recorded
/// in the ledger so a benchmark can explain its hit rate).
fn try_wrap(p: &HookPayload, rtk_out: &HookOutput, ctx: &Ctx) -> Result<Vec<u8>, &'static str> {
    let cache = &ctx.cfg.cache;
    if !cache.enabled {
        return Err("cache-off");
    }
    if rtk_out.code != 0 {
        return Err("rtk-error");
    }
    if p.run_in_background() {
        return Err("background");
    }
    let mut v: Value = serde_json::from_slice(&rtk_out.stdout).map_err(|_| "no-rewrite")?;
    let hso = v.get_mut("hookSpecificOutput").ok_or("no-rewrite")?;
    let final_cmd = hso
        .get("updatedInput")
        .and_then(|u| u.get("command"))
        .and_then(Value::as_str)
        .ok_or("no-rewrite")?
        .to_string();
    let parsed = cmdline::parse(&final_cmd);
    // Single commands and read-only chains alike: each cacheable segment gets its own
    // `rma exec`, so `&& || ; |` keep their meaning. Classified before the permission
    // check, so `not-allowed` only counts calls an allow rule would actually let the cache
    // serve (a write is `writes`, whatever the rules say).
    let points = cmdline::wrap_points(&parsed, cache)?;
    let repo = p
        .cwd
        .as_deref()
        .and_then(|c| repo_of(Path::new(c)))
        .ok_or("not-a-repo")?;
    if permissions::ask_or_deny_matches(&parsed, &permissions::Rules::load(&project_dir(&repo))) {
        return Err("rule-on-rewrite");
    }
    // Claude Code evaluates permission rules against the *rewritten* command. Wrapping a
    // call whose decision is left to the host would make the user approve
    // `rma exec … -- rtk …` (or get it denied in auto/dontAsk mode). So wrap only when RTK
    // allowed it (the user's allow rules cover the original command), or when permissions
    // are bypassed anyway. The one exception is opt-in (`cache.allow_sed_print`): RTK
    // left the decision open and our own check passes, the same one `own_wrap` uses.
    match hso.get("permissionDecision").and_then(Value::as_str) {
        Some("allow") => {}
        None if p.permission_mode.as_deref() == Some("bypassPermissions") => {}
        None if cache.allow_sed_print
            && p.command()
                .is_some_and(|c| self_allowed(p, &cmdline::parse(c), cache)) =>
        {
            hso["permissionDecision"] = Value::String("allow".into());
            hso["permissionDecisionReason"] = Value::String(SELF_ALLOWED.into());
        }
        _ => return Err("not-allowed"),
    }
    hso["updatedInput"]["command"] = Value::String(wrap_line(&ctx.rma_bin, p, &final_cmd, &points));
    serde_json::to_vec(&v).map_err(|_| "no-rewrite")
}

const SELF_ALLOWED: &str =
    "rma: read-only command allowed by your settings, served through the shared cache";

/// Our own permission check (see [`permissions`]) for a read-only line.
fn self_allowed(p: &HookPayload, parsed: &cmdline::Parsed, cache: &CacheConfig) -> bool {
    let Some(cwd) = p.cwd.as_deref().map(Path::new) else {
        return false;
    };
    let Some(repo) = repo_of(cwd) else {
        return false;
    };
    let project = project_dir(&repo);
    cmdline::is_read_only(parsed)
        && permissions::own_allow(
            parsed,
            cwd,
            &project,
            &permissions::Rules::load(&project),
            cache.allow_sed_print,
        )
}

enum AutoFix {
    /// rma's own check allows the line: RTK's rewrite, plus `allow`.
    Allow(Vec<u8>),
    /// An allow rule covers the rewritten command: Claude Code won't classify it.
    Keep,
    /// Run the command as Claude sent it, so the server's review stands.
    Drop,
}

/// An undecided RTK rewrite in auto mode (see [`AutoModeRewrites`]).
fn auto_mode_fix(
    p: &HookPayload,
    rtk_stdout: &[u8],
    original: &str,
    rewritten: &str,
    ctx: &Ctx,
) -> AutoFix {
    // A deny/ask rule on the rewritten form: run the original, so the rule still applies.
    let blocked = p
        .cwd
        .as_deref()
        .and_then(|c| repo_of(Path::new(c)))
        .is_some_and(|repo| {
            permissions::ask_or_deny_matches(
                &cmdline::parse(rewritten),
                &permissions::Rules::load(&project_dir(&repo)),
            )
        });
    if blocked {
        return AutoFix::Drop;
    }
    if self_allowed(p, &cmdline::parse(original), &ctx.cfg.cache) {
        if let Ok(mut v) = serde_json::from_slice::<Value>(rtk_stdout) {
            if let Some(hso) = v.get_mut("hookSpecificOutput").filter(|h| h.is_object()) {
                hso["permissionDecision"] = Value::String("allow".into());
                hso["permissionDecisionReason"] = Value::String(SELF_ALLOWED.into());
                if let Ok(out) = serde_json::to_vec(&v) {
                    return AutoFix::Allow(out);
                }
            }
        }
    }
    let covered = p.cwd.as_deref().map(Path::new).is_some_and(|cwd| {
        repo_of(cwd).is_some_and(|repo| {
            let project = project_dir(&repo);
            permissions::own_allow(
                &cmdline::parse(rewritten),
                cwd,
                &project,
                &permissions::Rules::load(&project),
                false,
            )
        })
    });
    if covered {
        AutoFix::Keep
    } else {
        AutoFix::Drop
    }
}

fn project_dir(repo: &str) -> PathBuf {
    std::env::var_os("CLAUDE_PROJECT_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(repo))
}

/// A read-only command RTK didn't rewrite: wrap it (and allow it) only when the user's
/// settings already allow it (see [`permissions`]).
fn own_wrap(p: &HookPayload, ctx: &Ctx) -> Result<Vec<u8>, &'static str> {
    let cache = &ctx.cfg.cache;
    if !cache.enabled {
        return Err("cache-off");
    }
    if p.run_in_background() {
        return Err("background");
    }
    let cmd = p.command().ok_or("no-rewrite")?;
    let parsed = cmdline::parse(cmd);
    let points = cmdline::wrap_points(&parsed, cache)?;
    let cwd = Path::new(p.cwd.as_deref().ok_or("not-a-repo")?);
    repo_of(cwd).ok_or("not-a-repo")?;
    let bypass = p.permission_mode.as_deref() == Some("bypassPermissions");
    if !bypass && !self_allowed(p, &parsed, cache) {
        return Err("no-rewrite");
    }
    let mut input = p.tool_input.clone();
    input["command"] = Value::String(wrap_line(&ctx.rma_bin, p, cmd, &points));
    let mut hso = serde_json::json!({
        "hookEventName": "PreToolUse",
        "permissionDecisionReason": SELF_ALLOWED,
        "updatedInput": input,
    });
    if !bypass {
        hso["permissionDecision"] = Value::String("allow".into());
    }
    serde_json::to_vec(&serde_json::json!({ "hookSpecificOutput": hso })).map_err(|_| "no-rewrite")
}

fn pre_bash(host: Host, stdin: &[u8], p: &HookPayload, ctx: &Ctx) -> HookOutput {
    let (mut out, _ran) = passthrough(host, stdin, ctx.cfg);
    let original = p.command().unwrap_or_default().to_string();
    let decision = if out.code == 0 {
        rtk::parse_decision(&out.stdout)
    } else {
        rtk::RtkDecision::default()
    };
    let mut rewritten = decision
        .updated_command
        .as_deref()
        .is_some_and(|c| c != original);
    let mut final_cmd = decision
        .updated_command
        .clone()
        .unwrap_or_else(|| original.clone());

    let (wrapped, mut note) = match try_wrap(p, &out, ctx) {
        Ok(w) => (Some(w), None),
        // RTK left the command alone: decide ourselves, from the user's allow rules.
        Err("no-rewrite")
            if host == Host::Claude && out.code == 0 && decision.permission_decision.is_none() =>
        {
            match own_wrap(p, ctx) {
                Ok(w) => (Some(w), Some("own-allow".to_string())),
                Err(why) => (None, Some(why.to_string())),
            }
        }
        Err(why) => (None, Some(why.to_string())),
    };
    // rtk-ai/rtk#4627: in auto mode, a rewrite nobody allowed costs a classifier request.
    if host == Host::Claude
        && wrapped.is_none()
        && rewritten
        && decision.permission_decision.is_none()
        && p.permission_mode.as_deref() == Some("auto")
        && ctx.cfg.rtk.auto_mode_rewrites == AutoModeRewrites::AllowedOnly
    {
        match auto_mode_fix(p, &out.stdout, &original, &final_cmd, ctx) {
            AutoFix::Allow(stdout) => out.stdout = stdout,
            AutoFix::Keep => {}
            AutoFix::Drop => {
                out.stdout.clear();
                rewritten = false;
                final_cmd = original.clone();
                note = Some("auto-unrewritten".into());
            }
        }
    }
    if wrapped.is_none() {
        if let Some(w) = bash_writer(p, &final_cmd) {
            if w.kind == "bash" {
                ctx.sink.send(Op::WriterBegin(w));
            }
        }
    }

    if ctx.cfg.ledger.enabled {
        let agent = p.agent();
        let keep = |s: String| ctx.cfg.ledger.record_commands.then_some(s);
        ctx.sink.send(Op::LedgerPre(LedgerPre {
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
            cache_status: if wrapped.is_some() {
                "wrapped"
            } else {
                "bypass"
            }
            .into(),
            note,
        }));
    }
    if let Some(new_stdout) = wrapped {
        out.stdout = new_stdout;
    }
    out
}

fn post_bash(p: &HookPayload, ctx: &Ctx) {
    let cmd = p.command().unwrap_or_default();
    // Always close the window for this tool_use_id; bump the epoch only for writers.
    if let Some(w) = bash_writer(p, cmd) {
        ctx.sink.send(Op::WriterEnd(w));
    }
    ledger_post(p, ctx, Some(cmd));
}

fn ledger_post(p: &HookPayload, ctx: &Ctx, cmd: Option<&str>) {
    if !ctx.cfg.ledger.enabled {
        return;
    }
    let agent = p.agent();
    ctx.sink.send(Op::LedgerPost(LedgerPost {
        ts_ms: now_ms(),
        session_id: agent.session_id,
        agent: agent.agent,
        agent_type: p.agent_type.clone(),
        tool_use_id: p.tool_use_id.clone().unwrap_or_default(),
        tool_name: p.tool().to_owned(),
        final_cmd: cmd
            .filter(|_| ctx.cfg.ledger.record_commands)
            .map(str::to_string),
        output_bytes: p.tool_output_bytes(),
        duration_ms: p.duration_ms,
        failed: p.event() == "PostToolUseFailure",
        cwd: p.cwd.clone(),
    }));
}

/// Budget level of this agent (Ok when budgets are off or the daemon is unreachable).
fn budget(p: &HookPayload, ctx: &Ctx, notify: bool) -> BudgetStatus {
    if !ctx.cfg.budgets.any() {
        return BudgetStatus::default();
    }
    let agent = p.agent();
    let is_main = agent.agent == rma_core::agent::MAIN_AGENT;
    ctx.sink
        .send(Op::BudgetCheck(BudgetQuery {
            session_id: agent.session_id,
            agent: agent.agent,
            is_main,
            limits: ctx.cfg.budgets.clone(),
            notify,
        }))
        .filter(|r| r.ok)
        .and_then(|r| serde_json::from_value(r.data).ok())
        .unwrap_or_default()
}

fn hard_deny(b: &BudgetStatus, ctx: &Ctx) -> Option<HookOutput> {
    if b.level != Level::Hard || ctx.cfg.budgets.hard_action != HardAction::Deny {
        return None;
    }
    let out = serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": rma_core::budget::deny_reason(&ctx.cfg.budgets, b),
        }
    });
    Some(HookOutput {
        stdout: serde_json::to_vec(&out).unwrap_or_default(),
        ..Default::default()
    })
}

/// One-time notice when this call made the agent cross a budget level.
fn post_budget(p: &HookPayload, ctx: &Ctx) -> HookOutput {
    let b = budget(p, ctx, true);
    if !b.newly {
        return HookOutput::default();
    }
    let out = serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": p.event(),
            "additionalContext": rma_core::budget::notice(&ctx.cfg.budgets, &b),
        }
    });
    HookOutput {
        stdout: serde_json::to_vec(&out).unwrap_or_default(),
        ..Default::default()
    }
}

fn read_event(p: &HookPayload) -> Option<ReadEvent> {
    let path = p.tool_input.get("file_path").and_then(Value::as_str)?;
    let num = |k: &str| {
        p.tool_input
            .get(k)
            .and_then(Value::as_u64)
            .map(|n| n.to_string())
            .unwrap_or_default()
    };
    let agent = p.agent();
    Some(ReadEvent {
        session_id: agent.session_id,
        agent: agent.agent,
        path: path.to_string(),
        range: format!("{}:{}", num("offset"), num("limit")),
        sig: rma_core::cachekey::stat_sig(Path::new(path)),
    })
}

fn pre_read(p: &HookPayload, ctx: &Ctx) -> HookOutput {
    let Some(ev) = read_event(p) else {
        return HookOutput::default();
    };
    let path = ev.path.clone();
    let reply = ctx
        .sink
        .send(Op::ReadCheck(ev))
        .filter(|r| r.ok)
        .and_then(|r| serde_json::from_value::<ReadReply>(r.data).ok())
        .unwrap_or_default();
    if !reply.dedup {
        return HookOutput::default();
    }
    let age = exec::human_age(now_ms() - reply.since_ms);
    let reason = format!(
        "rma: {path} (same range) is unchanged since you read it {age} ago, so its content is \
         already in your context. Reading it again now returns the full content."
    );
    let out = serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        }
    });
    HookOutput {
        stdout: serde_json::to_vec(&out).unwrap_or_default(),
        stderr: vec![],
        code: 0,
    }
}

#[cfg(all(test, unix))]
mod tests;
