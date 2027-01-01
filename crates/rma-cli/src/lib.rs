//! `rtk_mult_agent` / `rma` command line.

pub mod account;
pub mod chat;
pub mod codex;
pub mod install;
mod markdown;
pub mod proxy_cmd;
pub mod settings;
pub mod setup;
pub mod ui;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use install::Scope;
use rma_core::protocol::{AgentGain, GainQuery, Op};
use rma_core::{estimate_tokens, Config};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "rtk_mult_agent",
    version,
    about = "Token-saving layer for many AI coding agents at once, in front of RTK.\n\
             Independent project, not affiliated with rtk-ai."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
// Parsed once per process.
#[allow(clippy::large_enum_variant)]
enum Cmd {
    /// Hook entry point called by the agent (reads the hook JSON on stdin).
    Hook {
        #[arg(value_enum)]
        agent: HookAgent,
    },
    /// Run a command through the shared cache (inserted by the hook; not for direct use).
    #[command(hide = true)]
    Exec {
        #[arg(long)]
        session: String,
        #[arg(long)]
        agent: String,
        #[arg(long, default_value = "")]
        tool_use: String,
        #[arg(long)]
        agent_type: Option<String>,
        /// stdout feeds a pipe: hit header on stderr, never a pointer.
        #[arg(long)]
        piped: bool,
        #[arg(last = true, required = true)]
        argv: Vec<String>,
    },
    /// Everything in one command, once per machine: the global hook, subagents on Haiku
    /// through the proxy, and a `claude` shell function that uses it. Undo with --undo.
    Setup {
        /// Remove everything `rma setup` added.
        #[arg(long)]
        undo: bool,
        /// Show what would change, write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Only the hook: no proxy config, no shell function.
        #[arg(long)]
        no_proxy: bool,
        /// Shell to configure (default: from $SHELL).
        #[arg(long, value_enum)]
        shell: Option<setup::Shell>,
        /// Also allow read-only commands (git status/log/diff/show, ls, cat, head, wc, rg,
        /// grep, …) in ~/.claude/settings.json, so the shared cache can serve them.
        /// Claude Code then runs them without asking. `--undo` removes them.
        #[arg(long)]
        allow_reads: bool,
    },
    /// Install the hook. Default: this project's .claude/settings.local.json.
    Init {
        /// Install in ~/.claude/settings.json instead, replacing RTK's own Bash hook entry.
        #[arg(long)]
        global: bool,
        /// Install in Codex CLI (~/.codex/hooks.json) instead, and have Codex trust it.
        #[arg(long, conflicts_with = "global")]
        codex: bool,
        /// Show what would change, write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Project directory (default: git toplevel of the current directory).
        #[arg(long)]
        project: Option<PathBuf>,
        /// Print the full resulting settings file (with --dry-run).
        #[arg(long)]
        show: bool,
    },
    /// Remove the hook and restore what init changed.
    Uninstall {
        #[arg(long)]
        global: bool,
        /// Remove it from Codex CLI.
        #[arg(long, conflicts_with = "global")]
        codex: bool,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Check rtk, the daemon, the config and every settings file that can run Bash hooks.
    Doctor,
    /// Daemon status and ledger totals.
    Status,
    /// Per-agent ledger (byte-based estimates).
    Gain {
        /// One row per agent (default: totals only).
        #[arg(long)]
        by_agent: bool,
        /// Break down by repository (with --by-agent: repo, session and agent).
        #[arg(long)]
        by_repo: bool,
        /// Only this session.
        #[arg(long)]
        session: Option<String>,
        /// Exact token usage per agent recorded by the proxy (`rma proxy`).
        #[arg(long)]
        usage: bool,
        #[arg(long, value_enum, default_value_t = Format::Table)]
        format: Format,
    },
    /// Phase-2 API proxy: real token usage per agent, opt-in transforms.
    Proxy {
        #[arg(value_enum)]
        action: proxy_cmd::ProxyAction,
    },
    /// List session checkpoints saved in this project (F7, `checkpoint.enabled`).
    Sessions {
        /// Project dir (default: current dir's repo root).
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Put a checkpointed transcript back where Claude Code looks for it, then print the
    /// command to resume. Never overwrites a longer original.
    Restore {
        /// Session id or unique prefix (default: most recent checkpoint).
        session: Option<String>,
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Print the shared repo map (F5) for the current repo.
    Map {
        #[arg(long)]
        max_chars: Option<usize>,
        /// List the other local repos this repo depends on (M7).
        #[arg(long, conflicts_with = "api")]
        deps: bool,
        /// API map (public items) of a related repo by name, or of any directory.
        #[arg(long, value_name = "NAME|DIR")]
        api: Option<String>,
    },
    /// Stdio MCP server (register with: claude mcp add rma -- rtk_mult_agent mcp).
    Mcp {
        /// Serve only the peer tools (rma_peers, rma_send, rma_inbox) and keep this Claude
        /// Code process listed as a peer. `rma account run` adds it on its own; for plain
        /// `claude`: claude mcp add rma-peers -- rma mcp --peers
        #[arg(long)]
        peers: bool,
        /// Serve only the team tools: ask another agent, or give a goal to the team
        /// (see docs/COLLABORATION.md): claude mcp add rma-team -- rma mcp --team
        #[arg(long, conflicts_with = "peers")]
        team: bool,
        /// Used by `rma chat`: put Claude Code's permission questions to the user.
        #[arg(long, hide = true, value_name = "DIR")]
        ask: Option<PathBuf>,
    },
    /// Claude Code and Codex as one agent: you talk to one voice; behind it both think,
    /// share the work on this project and check each other. With text: one answer, then exit.
    One {
        #[command(flatten)]
        opts: chat::StartOpts,
        /// Continue a conversation: an id, a unique prefix, or nothing for the last one.
        #[arg(long, value_name = "ID", num_args = 0..=1)]
        resume: Option<Option<String>>,
        #[arg(trailing_var_arg = true)]
        text: Vec<String>,
    },
    /// Several Claude accounts on one machine, one per terminal (see docs/ACCOUNTS.md).
    Account {
        #[command(subcommand)]
        action: account::AccountAction,
    },
    /// Claude Code sessions on this machine that can message each other (any account).
    Peers {
        #[arg(long, value_enum, default_value_t = Format::Table)]
        format: Format,
    },
    /// Send a message to Claude Code sessions: a peer id (`work:1234`), an account name,
    /// a pid or `*`. It reaches the agent on its next prompt or tool call (at once with
    /// `rma account run --channel`).
    Send { to: String, text: Vec<String> },
    /// One conversation with several agents (Claude Code, Codex, …): they answer you, and
    /// read, question and answer each other. See docs/COLLABORATION.md.
    #[command(args_conflicts_with_subcommands = true)]
    Chat {
        #[command(subcommand)]
        action: Option<chat::ChatAction>,
        #[command(flatten)]
        opts: chat::StartOpts,
        /// Continue a conversation: an id, a unique prefix, or nothing for the last one.
        #[arg(long, value_name = "ID", num_args = 0..=1)]
        resume: Option<Option<String>>,
    },
    /// Per-agent tool-output spend against the [budgets] limits (F3).
    Budget {
        #[arg(long)]
        session: Option<String>,
        #[arg(long, value_enum, default_value_t = Format::Table)]
        format: Format,
    },
    /// Control the daemon (rmad).
    Daemon {
        #[arg(value_enum)]
        action: DaemonAction,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum HookAgent {
    Claude,
    /// Codex CLI (`rma init --codex`).
    Codex,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum Format {
    Table,
    Json,
}

#[derive(Clone, Copy, ValueEnum)]
enum DaemonAction {
    Start,
    Stop,
    Restart,
    Status,
}

/// Entry point shared by the `rtk_mult_agent` and `rma` binaries.
pub fn main() -> ! {
    let cli = Cli::parse();
    let code = match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("rtk_mult_agent: {e:#}");
            1
        }
    };
    std::process::exit(code)
}

fn run(cli: Cli) -> Result<i32> {
    match cli.cmd {
        Cmd::Hook { agent } => hook(matches!(agent, HookAgent::Codex)),
        Cmd::Setup {
            undo,
            dry_run,
            no_proxy,
            shell,
            allow_reads,
        } => setup::run(setup::Opts {
            undo,
            dry_run,
            no_proxy,
            shell,
            allow_reads,
        }),
        Cmd::Init {
            codex: true,
            dry_run,
            show,
            ..
        } => {
            let plan = codex::install(dry_run)?;
            print_plan("init", &plan, dry_run);
            if dry_run && show {
                if let Some(c) = &plan.new_content {
                    println!("--- {} (after)\n{c}", plan.path.display());
                }
            }
            Ok(0)
        }
        Cmd::Init {
            global,
            dry_run,
            project,
            show,
            ..
        } => {
            let project = resolve_project(project)?;
            let plan = install::init(
                scope(global),
                &project,
                &install::our_hook_command(),
                dry_run,
            )?;
            print_plan("init", &plan, dry_run);
            if dry_run && show {
                if let Some(c) = &plan.new_content {
                    println!("--- {} (after)\n{c}", plan.path.display());
                }
            }
            Ok(0)
        }
        Cmd::Uninstall {
            codex: true,
            dry_run,
            ..
        } => {
            let plan = codex::uninstall(dry_run)?;
            print_plan("uninstall", &plan, dry_run);
            Ok(0)
        }
        Cmd::Uninstall {
            global,
            dry_run,
            project,
            ..
        } => {
            let project = resolve_project(project)?;
            let plan = install::uninstall(scope(global), &project, dry_run)?;
            print_plan("uninstall", &plan, dry_run);
            Ok(0)
        }
        Cmd::Exec {
            session,
            agent,
            tool_use,
            agent_type,
            piped,
            argv,
        } => {
            let cfg = Config::load_or_default();
            Ok(rma_hook::exec::run(
                &rma_hook::exec::ExecArgs {
                    session,
                    agent,
                    agent_type,
                    tool_use,
                    piped,
                    argv,
                },
                &cfg,
            ))
        }
        Cmd::Doctor => doctor(),
        Cmd::Status => status(),
        Cmd::Gain {
            usage: true,
            by_repo,
            session,
            format,
            ..
        } => proxy_cmd::usage(
            &Config::load_or_default(),
            session,
            by_repo,
            format == Format::Json,
        ),
        Cmd::Gain {
            by_agent,
            by_repo,
            session,
            format,
            ..
        } => gain(session, by_agent, by_repo, format),
        Cmd::Proxy { action } => proxy_cmd::run(action),
        Cmd::Budget { session, format } => budget(session, format),
        Cmd::Map {
            max_chars,
            deps,
            api,
        } => {
            let cfg = Config::load_or_default();
            let cwd = std::env::current_dir()?;
            let max = max_chars.unwrap_or(cfg.map.max_chars);
            if let Some(dir) = api.as_deref().map(Path::new).filter(|p| p.is_dir()) {
                let (m, _) =
                    rma_map::api_shared(&dir.canonicalize()?, max, &rma_core::paths::maps_dir())?;
                print!("{}", m.text);
                return Ok(0);
            }
            if deps || api.is_some() {
                let root = rma_core::cachekey::find_repo_root_fast(&cwd)
                    .ok_or_else(|| anyhow::anyhow!("not inside a git repository"))?;
                let text = rma_map::deps_map(
                    &root,
                    &cfg.map.related,
                    api.as_deref(),
                    max,
                    &rma_core::paths::maps_dir(),
                )?;
                print!("{text}");
                return Ok(0);
            }
            let root = rma_core::cachekey::find_repo_root_fast(&cwd)
                .ok_or_else(|| anyhow::anyhow!("not inside a git repository"))?;
            let (m, _) = rma_map::build_shared(&root, max, &rma_core::paths::maps_dir())?;
            print!("{}", m.text);
            Ok(0)
        }
        // A client talks JSON over a pipe; a person at a terminal would wait for nothing.
        Cmd::Mcp {
            ask: None,
            peers,
            team,
        } if std::io::IsTerminal::is_terminal(&std::io::stdin()) => {
            let flag = match (peers, team) {
                (true, _) => " --peers",
                (_, true) => " --team",
                _ => "",
            };
            let name = match (peers, team) {
                (true, _) => "rma-peers",
                (_, true) => "rma-team",
                _ => "rma",
            };
            eprintln!(
                "rma mcp is a server for an MCP client such as Claude Code: it reads JSON-RPC on \
                 stdin and waits for it, so in a terminal it seems stuck.\n\
                 Register it once and Claude Code starts it when needed:\n  \
                 claude mcp add {name} -- rma mcp{flag}\n\
                 Check it with /mcp inside Claude Code."
            );
            Ok(2)
        }
        Cmd::Mcp { ask: Some(dir), .. } => {
            rma_collab::ask::serve(&dir, std::io::stdin().lock())?;
            Ok(0)
        }
        Cmd::One { opts, resume, text } => chat::one(opts, resume, &text.join(" ")),
        Cmd::Mcp { team: true, .. } => {
            chat::mcp::serve(Config::load()?.collaboration, std::io::stdin().lock())?;
            Ok(0)
        }
        Cmd::Mcp { peers: true, .. } => {
            let cfg = Config::load_or_default();
            rma_mcp::peers::serve(cfg, std::io::stdin().lock(), Box::new(std::io::stdout()))?;
            Ok(0)
        }
        Cmd::Mcp { peers: false, .. } => {
            let cfg = Config::load_or_default();
            rma_mcp::serve(cfg, std::io::stdin().lock(), std::io::stdout().lock())?;
            Ok(0)
        }
        Cmd::Account { action } => account::run(action),
        Cmd::Chat {
            action,
            opts,
            resume,
        } => chat::run(action, opts, resume),
        Cmd::Peers { format } => peers(format),
        Cmd::Send { to, text } => send(&to, &text.join(" ")),
        Cmd::Sessions { project } => sessions(project),
        Cmd::Restore { session, project } => restore(session, project),
        Cmd::Daemon { action } => daemon(action),
    }
}

fn scope(global: bool) -> Scope {
    if global {
        Scope::Global
    } else {
        Scope::Project
    }
}

fn resolve_project(p: Option<PathBuf>) -> Result<PathBuf> {
    let start = match p {
        Some(p) => p,
        None => std::env::current_dir()?,
    };
    Ok(install::project_root(&start))
}

pub(crate) fn print_plan(what: &str, plan: &install::Plan, dry_run: bool) {
    let tag = if dry_run {
        format!("  {}", ui::yellow("dry run, nothing written"))
    } else {
        String::new()
    };
    println!(
        "{} {}{tag}",
        ui::bold_cyan(what),
        ui::dim(&plan.path.display().to_string())
    );
    if plan.changes.is_empty() {
        println!("  {} nothing to change", ui::ok_mark());
    }
    for c in &plan.changes {
        println!("  {} {}", ui::dim("•"), ui::plan_line(c));
    }
    for w in &plan.warnings {
        println!("  {} {}", ui::warn_mark(), ui::yellow(w));
    }
    if !dry_run && !plan.changes.is_empty() {
        let next = if what == "init" {
            if plan.path.ends_with("hooks.json") {
                "next: `rma doctor`, then use Codex as usual and see `rma gain --by-agent`"
            } else {
                "next: `rma doctor`, then use Claude Code as usual and see `rma gain`"
            }
        } else {
            "done"
        };
        println!("  {} {}", ui::ok_mark(), ui::dim(next));
    }
}

fn hook(codex: bool) -> Result<i32> {
    let mut input = Vec::new();
    std::io::stdin().read_to_end(&mut input)?;
    if codex {
        input = codex::tag(&input);
    }
    let cfg = Config::load_or_default();
    let sink = rma_hook::daemon::LazyDaemon::new(&cfg);
    let ctx = rma_hook::Ctx {
        cfg: &cfg,
        sink: &sink,
        rma_bin: std::env::current_exe()?,
    };
    let out = if codex {
        rma_hook::handle_codex(&input, &ctx)
    } else {
        rma_hook::handle(&input, &ctx)
    };
    std::io::stdout().write_all(&out.stdout)?;
    std::io::stderr().write_all(&out.stderr)?;
    Ok(out.code)
}

pub(crate) fn client(cfg: &Config) -> rma_core::client::Client {
    rma_core::client::Client::new(
        rma_core::paths::socket_file(),
        std::time::Duration::from_millis(cfg.daemon.request_timeout_ms.max(1000)),
    )
}

fn daemon(action: DaemonAction) -> Result<i32> {
    let cfg = Config::load_or_default();
    let c = client(&cfg);
    let stop = |c: &rma_core::client::Client| -> bool {
        if !c.ping() {
            return false;
        }
        let _ = c.call(Op::Shutdown);
        for _ in 0..50 {
            if !c.ping() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        true
    };
    let start = |c: &rma_core::client::Client| -> Result<i32> {
        if c.ping() {
            println!("rmad already running ({})", c.socket().display());
            return Ok(0);
        }
        rma_hook::daemon::spawn_detached()
            .with_context(|| format!("start {}", rma_hook::daemon::rmad_path().display()))?;
        for _ in 0..50 {
            if c.ping() {
                println!("rmad started ({})", c.socket().display());
                return Ok(0);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        eprintln!(
            "rmad did not come up; see {}",
            rma_core::paths::log_file().display()
        );
        Ok(1)
    };
    match action {
        DaemonAction::Start => start(&c),
        DaemonAction::Stop => {
            println!(
                "{}",
                if stop(&c) {
                    "rmad stopped"
                } else {
                    "rmad not running"
                }
            );
            Ok(0)
        }
        DaemonAction::Restart => {
            stop(&c);
            start(&c)
        }
        DaemonAction::Status => match c.call(Op::Ping) {
            Ok(r) if r.ok => {
                println!("rmad running: {} ({})", r.data, c.socket().display());
                Ok(0)
            }
            _ => {
                println!("rmad not running ({})", c.socket().display());
                Ok(3)
            }
        },
    }
}

fn load_gain(session: Option<String>) -> Result<Vec<AgentGain>> {
    load_gain_q(GainQuery {
        session_id: session,
        ..Default::default()
    })
}

fn load_gain_q(q: GainQuery) -> Result<Vec<AgentGain>> {
    let db = rma_core::paths::db_file();
    if !db.exists() {
        return Ok(vec![]);
    }
    let store = rma_daemon::store::Store::open(&db)?;
    // Best effort: settle finished calls against RTK's history.db (read-only).
    if let Some(rtk_db) = rma_daemon::rtk_history::default_path() {
        if let Err(e) = store.reconcile_rtk(&rtk_db, rma_core::protocol::now_ms()) {
            eprintln!("note: RTK history correlation skipped: {e}");
        }
    }
    store.gain(&q)
}

pub(crate) fn short(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn pct(part: u64, whole: u64) -> String {
    if whole == 0 {
        "-".into()
    } else {
        format!("{:.0}%", part as f64 * 100.0 / whole as f64)
    }
}

fn gain_json(r: &AgentGain) -> serde_json::Value {
    serde_json::json!({
        "repo": r.repo,
        "session_id": r.session_id,
        "agent": r.agent,
        "agent_type": r.agent_type,
        "calls": r.calls,
        "read_calls": r.read_calls,
        "received": {
            "output_bytes": r.output_bytes,
            "tokens_est": estimate_tokens(r.output_bytes),
        },
        "rtk": {
            "rewritten_calls": r.rtk_rewritten_calls,
            "matched_calls": r.rtk_matched_calls,
            "ambiguous_calls": r.rtk_ambiguous_calls,
            "cache_served_calls": r.rtk_cached_calls,
            "input_tokens_est": r.rtk_input_tokens,
            "output_tokens_est": r.rtk_output_tokens,
            "saved_tokens_est": r.rtk_saved_tokens,
        },
        "rma": {
            "cache_served_calls": r.cache_hits,
            "cache_segments": r.cache_segments,
            "served_segments": r.served_segments,
            "pointer_saved_bytes": r.pointer_saved_bytes,
            "pointer_saved_tokens_est": estimate_tokens(r.pointer_saved_bytes),
            "command_time_saved_ms": r.saved_ms,
        },
        "first_ts_ms": r.first_ts_ms,
        "last_ts_ms": r.last_ts_ms,
    })
}

fn total(rows: &[AgentGain]) -> AgentGain {
    let mut t = AgentGain {
        agent: "TOTAL".into(),
        ..Default::default()
    };
    for r in rows {
        t.calls += r.calls;
        t.read_calls += r.read_calls;
        t.rtk_rewritten_calls += r.rtk_rewritten_calls;
        t.output_bytes += r.output_bytes;
        t.cache_hits += r.cache_hits;
        t.cache_segments += r.cache_segments;
        t.served_segments += r.served_segments;
        t.pointer_saved_bytes += r.pointer_saved_bytes;
        t.saved_ms += r.saved_ms;
        t.rtk_matched_calls += r.rtk_matched_calls;
        t.rtk_ambiguous_calls += r.rtk_ambiguous_calls;
        t.rtk_cached_calls += r.rtk_cached_calls;
        t.rtk_input_tokens += r.rtk_input_tokens;
        t.rtk_output_tokens += r.rtk_output_tokens;
        t.rtk_saved_tokens += r.rtk_saved_tokens;
    }
    t.first_ts_ms = rows.iter().map(|r| r.first_ts_ms).min().unwrap_or(0);
    t.last_ts_ms = rows.iter().map(|r| r.last_ts_ms).max().unwrap_or(0);
    t
}

/// One row per repository: the per-agent rows of each repo summed.
fn per_repo(rows: &[AgentGain]) -> Vec<AgentGain> {
    let mut by: std::collections::BTreeMap<Option<String>, Vec<AgentGain>> = Default::default();
    for r in rows {
        by.entry(r.repo.clone()).or_default().push(r.clone());
    }
    by.into_iter()
        .map(|(repo, rs)| {
            let mut t = total(&rs);
            t.agent = "REPO".into();
            t.repo = repo;
            t
        })
        .collect()
}

fn gain(session: Option<String>, by_agent: bool, by_repo: bool, format: Format) -> Result<i32> {
    let mut rows = load_gain_q(GainQuery {
        session_id: session.clone(),
        by_repo,
        ..Default::default()
    })?;
    let t = total(&rows);
    if by_repo && !by_agent {
        rows = per_repo(&rows);
    }
    let by_agent = by_agent || by_repo;
    if format == Format::Json {
        let mut out = serde_json::json!({
            "estimates": "all token figures are byte/char counts divided by 4 (no tokenizer)",
            "rtk_note": "RTK figures come from RTK's history.db, attributed to an agent only when exactly one call matches (same cwd, time window, command); ambiguous calls are excluded",
            "rma_note": "pointer savings are tokens not re-sent to the same agent; cache hits for other agents save command time, not tokens",
            "total": gain_json(&t),
            "uncached_bash_calls": load_bypass_reasons(session)
                .into_iter()
                .map(|(note, n)| serde_json::json!({ "reason": note, "calls": n }))
                .collect::<Vec<_>>(),
        });
        if by_agent {
            let key = if by_repo { "rows" } else { "agents" };
            out[key] = rows.iter().map(gain_json).collect();
        }
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(0);
    }
    if rows.is_empty() {
        println!(
            "{} no ledger data yet: use Claude Code in a project, then come back. {}",
            ui::warn_mark(),
            ui::dim("(`rma doctor` checks the setup)")
        );
        return Ok(0);
    }
    if !by_agent {
        let hint = if t.cache_hits == 0 {
            cache_idle_hint(&load_bypass_reasons(session), 0)
        } else {
            vec![]
        };
        gain_panel(&rows, &t, &hint);
        return Ok(0);
    }
    let shown: Vec<&AgentGain> = rows.iter().chain(std::iter::once(&t)).collect();
    let repo_col = |r: &AgentGain| -> String {
        if !by_repo {
            return String::new();
        }
        let name = match &r.repo {
            Some(p) => Path::new(p)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.clone()),
            None if r.agent == "TOTAL" => "ALL".into(),
            None => "(no repo)".into(),
        };
        format!("{:<16} ", short(&name, 16))
    };
    let sep = ui::dim("│");
    let mut head = String::new();
    if by_repo {
        head.push_str(&format!("{:<16} ", "REPO"));
    }
    head.push_str(&format!(
        "{:<9} {:<18} {:<14} {:>6} {:>8}",
        "SESSION", "AGENT", "TYPE", "CALLS", "~RECV"
    ));
    println!(
        "{} {sep} {} {sep} {}",
        ui::bold(&head),
        ui::bold(&format!("{:>8} {:>8} {:>5}", "RTK RAW", "RTK SAVE", "RTK%")),
        ui::bold(&format!("{:>5} {:>8} {:>8}", "HITS", "PTR SAVE", "TIME"))
    );
    for r in shown {
        let is_total = r.agent == "TOTAL";
        let left = format!(
            "{}{:<9} {:<18} {:<14} {:>6} {:>8}",
            repo_col(r),
            short(&r.session_id, 8),
            short(&r.agent, 18),
            short(r.agent_type.as_deref().unwrap_or("-"), 14),
            ui::human(r.calls),
            ui::human(estimate_tokens(r.output_bytes)),
        );
        let rtk = format!(
            "{:>8} {:>8} {:>5}",
            ui::human(r.rtk_input_tokens),
            ui::human(r.rtk_saved_tokens),
            pct(r.rtk_saved_tokens, r.rtk_input_tokens),
        );
        let rma = format!(
            "{:>5} {:>8} {:>7.1}s",
            ui::human(r.cache_hits),
            ui::human(estimate_tokens(r.pointer_saved_bytes)),
            r.saved_ms as f64 / 1000.0
        );
        if is_total {
            println!(
                "{} {sep} {} {sep} {}",
                ui::bold(&left),
                ui::bold_green(&rtk),
                ui::bold_green(&rma)
            );
        } else {
            println!("{left} {sep} {} {sep} {}", ui::green(&rtk), ui::cyan(&rma));
        }
    }
    println!(
        "{}",
        ui::dim(&format!(
            "Estimates (bytes ÷ 4). RTK: of {} rewritten calls, {} matched in RTK's history, \
             {} served by the rma cache (rtk did not run), {} ambiguous (excluded). \
             RTK% = RTK SAVE ÷ RTK RAW, matched calls only (the `rma gain` panel's % is of all tool output). \
             HITS / PTR SAVE / TIME: rma cache (pointers save tokens; hits for other agents save time).",
            t.rtk_rewritten_calls, t.rtk_matched_calls, t.rtk_cached_calls, t.rtk_ambiguous_calls
        ))
    );
    Ok(0)
}

/// What a ledger `cache_note` means, in a few words.
fn bypass_reason_text(note: &str) -> &'static str {
    match note {
        "not-allowed" => "no allow rule covers them (rma caches only allowed calls)",
        "unsupported-syntax" => "$( ), subshells or { } groups it can't check",
        "no-rewrite" => "RTK left them unchanged",
        "rule-on-rewrite" => "a deny/ask rule matches RTK's rewritten command (not cached)",
        "auto-unrewritten" => {
            "auto mode: RTK's rewrite skipped, no allow rule (each would cost a classifier request)"
        }
        "writes" => "not read-only",
        "not-cacheable" => "not on the cache allow list",
        "not-a-repo" => "outside a git repository",
        "background" => "run in the background",
        "cache-off" => "cache disabled ([cache] enabled = false)",
        "rtk-error" => "`rtk hook` failed (see `rma doctor`)",
        _ => "no reason recorded",
    }
}

/// Lines explaining an idle cache (no hits at all): the top reasons Bash calls ran
/// uncached and, when the main one has a fix, the fix. Empty when the cache served
/// anything or there is nothing to explain.
fn cache_idle_hint(reasons: &[(String, u64)], cache_hits: u64) -> Vec<String> {
    if cache_hits > 0 || reasons.is_empty() {
        return vec![];
    }
    let mut out: Vec<String> = reasons
        .iter()
        .take(3)
        .enumerate()
        .map(|(i, (note, n))| {
            let label = if i == 0 { "Why uncached" } else { "" };
            format!(
                "  {:<17}{:>8}   {}",
                label,
                ui::human(*n),
                ui::dim(&format!("{note}: {}", bypass_reason_text(note)))
            )
        })
        .collect();
    let fix = match reasons[0].0.as_str() {
        "not-allowed" | "auto-unrewritten" => Some(
            "fix: `rma setup --allow-reads` (again after an update) allows read-only commands \
             (git status, rg, cat, …)",
        ),
        "cache-off" => Some("fix: set [cache] enabled = true in rma's config.toml"),
        "rtk-error" => Some("fix: run `rma doctor`"),
        _ => None,
    };
    if let Some(f) = fix {
        out.push(format!("  {}", ui::yellow(f)));
    }
    out
}

fn load_bypass_reasons(session: Option<String>) -> Vec<(String, u64)> {
    let db = rma_core::paths::db_file();
    rma_daemon::store::Store::open(&db)
        .and_then(|s| {
            s.bypass_reasons(&GainQuery {
                session_id: session,
                ..Default::default()
            })
        })
        .unwrap_or_default()
}

/// The default `rma gain` view: one summary panel instead of a table.
fn gain_panel(rows: &[AgentGain], t: &AgentGain, idle_hint: &[String]) {
    let sessions: std::collections::BTreeSet<_> = rows.iter().map(|r| &r.session_id).collect();
    let received = estimate_tokens(t.output_bytes);
    let ptr_saved = estimate_tokens(t.pointer_saved_bytes);
    let saved = t.rtk_saved_tokens + ptr_saved;
    let would_have = received + saved;
    let frac = if would_have == 0 {
        0.0
    } else {
        saved as f64 / would_have as f64
    };
    let since = if t.first_ts_ms > 0 {
        format!(
            " · since {} ago",
            rma_hook::exec::human_age(rma_core::protocol::now_ms() - t.first_ts_ms)
        )
    } else {
        String::new()
    };
    let label = |s: &str| format!("  {:<17}", s);
    let num = |n: u64| format!("{:>8}", format!("~{}", ui::human(n)));

    println!();
    println!(
        "  {}  {}",
        ui::bold_cyan("rma gain"),
        ui::dim(&format!(
            "{} · {}{since}",
            ui::plural(sessions.len(), "session"),
            ui::plural(rows.len(), "agent")
        ))
    );
    println!("  {}", ui::dim(&"─".repeat(58)));
    println!(
        "{}{}   {}  {} {}",
        ui::bold(&label("Tokens saved")),
        ui::bold_green(&num(saved)),
        ui::bar(frac, 22),
        ui::bold_green(&format!("{:.0}%", frac * 100.0)),
        ui::dim("of all tool output")
    );
    println!(
        "{}{}   {}",
        label("  by RTK filters"),
        ui::green(&num(t.rtk_saved_tokens)),
        ui::dim(&format!(
            "{} of ~{} raw in {} matched calls",
            pct(t.rtk_saved_tokens, t.rtk_input_tokens),
            ui::human(t.rtk_input_tokens),
            ui::human(t.rtk_matched_calls)
        ))
    );
    println!(
        "{}{}   {}",
        label("  by rma cache"),
        ui::green(&num(ptr_saved)),
        ui::dim("repeats replaced by a pointer")
    );
    println!(
        "{}{}   {}",
        label("Tool output read"),
        num(received),
        ui::dim("tokens the agents actually received")
    );
    println!(
        "{}{}   {}",
        label("Commands"),
        format_args!("{:>8}", ui::human(t.calls)),
        ui::dim(&format!(
            "{} served from the shared cache · {:.1}s of run time saved",
            ui::human(t.cache_hits),
            t.saved_ms as f64 / 1000.0
        ))
    );
    for line in idle_hint {
        println!("{line}");
    }
    println!("  {}", ui::dim(&"─".repeat(58)));
    println!(
        "  {}",
        ui::dim("estimates (bytes ÷ 4) · per agent: rma gain --by-agent · real API tokens: rma gain --usage")
    );
    println!();
}

fn budget(session: Option<String>, format: Format) -> Result<i32> {
    let cfg = Config::load_or_default();
    let b = &cfg.budgets;
    let rows = load_gain(session)?;
    let db = rma_core::paths::db_file();
    let store = if rows.is_empty() {
        None
    } else {
        Some(rma_daemon::store::Store::open(&db)?)
    };
    let now = rma_core::protocol::now_ms();
    let mut global = 0;
    let mut view = Vec::new();
    for r in &rows {
        let spent = match &store {
            Some(s) => s.spend(&r.session_id, &r.agent, now)?,
            None => Default::default(),
        };
        global = spent.global_24h;
        let is_main = r.agent == rma_core::agent::MAIN_AGENT;
        let (level, scope) = rma_core::budget::level(b, spent, is_main);
        view.push((r, spent.agent, spent.session, level, scope));
    }
    if format == Format::Json {
        let out = serde_json::json!({
            "limits": b,
            "estimate": "tokens of tool output received = bytes / 4",
            "global_24h_tokens_est": global,
            "agents": view.iter().map(|(r, at, st, level, scope)| serde_json::json!({
                "session_id": r.session_id, "agent": r.agent, "agent_type": r.agent_type,
                "agent_tokens_est": at, "session_tokens_est": st,
                "level": level, "decided_by": scope,
            })).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(0);
    }
    if !b.any() {
        println!(
            "{}",
            ui::dim("budgets are off (set [budgets] per_agent_* / per_session_* / global_daily_* in the config)")
        );
    } else {
        let lim = |v: u64| {
            if v == 0 {
                "-".to_string()
            } else {
                v.to_string()
            }
        };
        println!(
            "{} {}",
            ui::bold_cyan("limits"),
            ui::dim(&format!(
            "(est. tokens): agent soft {} hard {} | session soft {} hard {} | all sessions, 24h: soft {} hard {} (now ~{global}) | main agent {} | hard action {:?}",
            lim(b.per_agent_soft), lim(b.per_agent_hard), lim(b.per_session_soft), lim(b.per_session_hard),
            lim(b.global_daily_soft), lim(b.global_daily_hard),
            if b.apply_to_main { "included" } else { "exempt from per-agent limits" },
            b.hard_action
        )));
    }
    println!(
        "{}",
        ui::bold(&format!(
            "{:<9} {:<18} {:<14} {:>10} {:>10}  LEVEL",
            "SESSION", "AGENT", "TYPE", "AGENT ~TK", "SESS ~TK"
        ))
    );
    for (r, at, st, level, scope) in &view {
        println!(
            "{:<9} {:<18} {:<14} {:>10} {:>10}  {}{}",
            short(&r.session_id, 8),
            short(&r.agent, 18),
            short(r.agent_type.as_deref().unwrap_or("-"), 14),
            ui::human(*at),
            ui::human(*st),
            match level {
                rma_core::budget::Level::Ok => ui::green("Ok"),
                rma_core::budget::Level::Soft => ui::yellow("Soft"),
                rma_core::budget::Level::Hard => ui::bold_red("Hard"),
            },
            if *level == rma_core::budget::Level::Ok {
                String::new()
            } else {
                ui::dim(&format!(" ({scope:?} limit)"))
            }
        );
    }
    Ok(0)
}

fn checkpoint_dir(project: Option<PathBuf>) -> Result<PathBuf> {
    let cfg = Config::load_or_default();
    let project = match project {
        Some(p) => p,
        None => {
            let cwd = std::env::current_dir()?;
            rma_core::cachekey::find_repo_root_fast(&cwd).unwrap_or(cwd)
        }
    };
    Ok(rma_hook::checkpoint::checkpoint_dir(
        &project,
        &cfg.checkpoint.dir,
    ))
}

fn sessions(project: Option<PathBuf>) -> Result<i32> {
    let dir = checkpoint_dir(project)?;
    let all = rma_hook::checkpoint::list(&dir);
    if all.is_empty() {
        println!(
            "{} no checkpoints in {} {}",
            ui::warn_mark(),
            dir.display(),
            ui::dim("(enable with [checkpoint] enabled = true)")
        );
        return Ok(0);
    }
    let now = rma_core::protocol::now_ms();
    println!(
        "{}",
        ui::bold(&format!(
            "{:<38} {:>8} {:>10} {:>5}  {:<14} HEAD",
            "SESSION", "AGO", "BYTES", "SUBS", "LAST EVENT"
        ))
    );
    for m in &all {
        println!(
            "{} {:>8} {:>10} {:>5}  {:<14} {}",
            ui::cyan(&format!("{:<38}", m.session_id)),
            rma_hook::exec::human_age(now - m.updated_ms),
            ui::human(m.transcript_bytes),
            m.subagents.len(),
            m.last_event,
            m.git_head.as_deref().unwrap_or("-")
        );
    }
    println!(
        "{}",
        ui::dim("resume: rma restore [<session>]  then  claude --resume <session>")
    );
    Ok(0)
}

fn restore(session: Option<String>, project: Option<PathBuf>) -> Result<i32> {
    use rma_hook::checkpoint::{self, Restore};
    let dir = checkpoint_dir(project)?;
    let all = checkpoint::list(&dir);
    let matches: Vec<_> = match &session {
        None => all.iter().take(1).collect(),
        Some(id) => all
            .iter()
            .filter(|m| m.session_id.starts_with(id.as_str()))
            .collect(),
    };
    let m = match matches.as_slice() {
        [m] => *m,
        [] => anyhow::bail!("no matching checkpoint in {}", dir.display()),
        _ => anyhow::bail!("{} checkpoints match; give a longer prefix", matches.len()),
    };
    match checkpoint::restore(&dir, m)? {
        Restore::AlreadyPresent => println!(
            "{} transcript already present: {}",
            ui::ok_mark(),
            m.transcript_source
        ),
        Restore::Restored { to, subagents } => println!(
            "{} restored {} {}",
            ui::ok_mark(),
            to.display(),
            ui::dim(&format!("({subagents} subagent transcripts)"))
        ),
    }
    println!(
        "{}",
        ui::bold(&format!(
            "cd {} && claude --resume {}",
            m.project_dir, m.session_id
        ))
    );
    Ok(0)
}

fn status() -> Result<i32> {
    let cfg = Config::load_or_default();
    let c = client(&cfg);
    match c.call(Op::Ping) {
        Ok(r) if r.ok => println!(
            "{} {} {}",
            ui::bold("daemon"),
            ui::bold_green("● running"),
            ui::dim(&r.data.to_string())
        ),
        _ => println!(
            "{} {} {}",
            ui::bold("daemon"),
            ui::dim("○ not running"),
            ui::dim("(starts on the first hook call)")
        ),
    }
    let rows = load_gain(None)?;
    let sessions: std::collections::BTreeSet<_> = rows.iter().map(|r| &r.session_id).collect();
    let calls: u64 = rows.iter().map(|r| r.calls).sum();
    let bytes: u64 = rows.iter().map(|r| r.output_bytes).sum();
    println!(
        "{} {} · {} · {} Bash calls · ~{} tokens received {}",
        ui::bold("ledger"),
        ui::plural(sessions.len(), "session"),
        ui::plural(rows.len(), "agent"),
        ui::human(calls),
        ui::human(estimate_tokens(bytes)),
        ui::dim("(`rma gain` for the savings)")
    );
    Ok(0)
}

fn doctor() -> Result<i32> {
    println!("{}", ui::bold_cyan("rma doctor"));
    let mut problems = 0;
    let mut check = |ok: bool, msg: String| {
        if ok {
            println!("  {} {msg}", ui::ok_mark());
        } else {
            println!("  {} {}", ui::fail_mark(), ui::red(&msg));
        }
        if !ok {
            problems += 1;
        }
    };

    let cfg_path = rma_core::paths::config_file();
    let cfg = match Config::load() {
        Ok(c) => {
            check(true, format!("config {}", cfg_path.display()));
            c
        }
        Err(e) => {
            check(false, format!("config {}: {e:#}", cfg_path.display()));
            Config::default()
        }
    };

    match std::process::Command::new(&cfg.rtk.binary)
        .arg("--version")
        .output()
    {
        Ok(o) if o.status.success() => check(
            true,
            format!("rtk: {}", String::from_utf8_lossy(&o.stdout).trim()),
        ),
        _ => check(
            false,
            format!(
                "rtk binary `{}` not found: commands will run unfiltered",
                cfg.rtk.binary
            ),
        ),
    }

    let rmad = rma_hook::daemon::rmad_path();
    let c = client(&cfg);
    let up = c.ping();
    check(
        up || cfg.daemon.autostart,
        format!(
            "daemon {} ({}; autostart={}, rmad={})",
            if up { "running" } else { "not running" },
            c.socket().display(),
            cfg.daemon.autostart,
            rmad.display()
        ),
    );

    let project = install::project_root(&std::env::current_dir()?);
    let files = [
        install::claude_config_dir().join("settings.json"),
        project.join(".claude/settings.json"),
        project.join(".claude/settings.local.json"),
    ];
    let mut ours = vec![];
    let mut rtk = vec![];
    for f in &files {
        let Ok(text) = std::fs::read_to_string(f) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            check(false, format!("{} is not valid JSON", f.display()));
            continue;
        };
        for cmd in settings::bash_pre_hooks(&v) {
            if settings::is_our_hook(&cmd) {
                ours.push(f.display().to_string());
            } else if settings::is_rtk_hook(&cmd) {
                rtk.push(f.display().to_string());
            }
        }
    }
    check(
        !ours.is_empty(),
        if ours.is_empty() {
            "rma hook not installed for this project (run `rma init --global`, or `rma init` for this project only)".to_string()
        } else {
            format!("rma Bash hook in {}", ours.join(", "))
        },
    );
    if codex::present() {
        match codex::status() {
            (false, _) => check(
                false,
                "rma hook not installed in Codex: its commands run unfiltered (run `rma init --codex`)"
                    .into(),
            ),
            (true, Ok(t)) if !t.is_empty() && t.iter().all(|t| t == "trusted" || t == "managed") => {
                check(true, format!("rma Bash hook in {}", codex::hooks_file().display()))
            }
            (true, Ok(t)) => check(
                false,
                format!(
                    "rma hook in {} but Codex does not run it ({}): run `rma init --codex` again",
                    codex::hooks_file().display(),
                    if t.is_empty() { "not listed".into() } else { t.join(", ") }
                ),
            ),
            (true, Err(e)) => check(
                false,
                format!("rma hook in {}, trust unknown: {e:#}", codex::hooks_file().display()),
            ),
        }
    }
    if !ours.is_empty() && !rtk.is_empty() {
        println!(
            "  {} {}",
            ui::warn_mark(),
            ui::yellow(&format!(
                "RTK also rewrites Bash in {}: both hooks race (last to finish wins). Output stays correct \
                 because rma includes RTK's rewrite; `rma init --global` removes the race.",
                rtk.join(", ")
            ))
        );
    }
    println!(
        "{}",
        if problems == 0 {
            ui::bold_green("all checks passed")
        } else {
            ui::bold_red(&format!("{problems} check(s) failed"))
        }
    );
    Ok(if problems == 0 { 0 } else { 1 })
}

fn daemon_request(op: Op) -> Result<serde_json::Value> {
    let cfg = Config::load_or_default();
    let mut conn =
        rma_hook::daemon::connect(&cfg).context("the rtk_mult_agent daemon is not reachable")?;
    let r = conn.request(op)?;
    if !r.ok {
        anyhow::bail!(r.error.unwrap_or_else(|| "daemon error".into()));
    }
    Ok(r.data)
}

fn peers(format: Format) -> Result<i32> {
    let list = daemon_request(Op::PeerList)?;
    if format == Format::Json {
        println!("{}", serde_json::to_string_pretty(&list)?);
        return Ok(0);
    }
    let list: Vec<rma_core::protocol::Peer> = serde_json::from_value(list)?;
    let me = std::env::var("CLAUDE_PID")
        .ok()
        .and_then(|p| p.parse().ok());
    println!("{}", rma_mcp::peers::render_peers(&list, me));
    Ok(0)
}

fn send(to: &str, text: &str) -> Result<i32> {
    if text.trim().is_empty() {
        anyhow::bail!("nothing to send");
    }
    // From inside a Claude Code session (its Bash tool) the sender is that session.
    let from_pid = std::env::var("CLAUDE_PID")
        .ok()
        .and_then(|p| p.parse().ok());
    let sent: rma_core::protocol::MsgSent =
        serde_json::from_value(daemon_request(Op::MsgSend(rma_core::protocol::MsgSend {
            from_pid,
            to: to.into(),
            text: text.into(),
        }))?)?;
    match rma_mcp::peers::sent_line(&sent, to) {
        Ok(line) => {
            println!("{line}");
            Ok(0)
        }
        Err(e) => {
            eprintln!("{e}");
            Ok(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reasons(v: &[(&str, u64)]) -> Vec<(String, u64)> {
        v.iter().map(|(n, c)| (n.to_string(), *c)).collect()
    }

    #[test]
    fn idle_cache_hint_names_top_reasons_and_the_fix() {
        let r = reasons(&[
            ("not-allowed", 334),
            ("unsupported-syntax", 219),
            ("no-rewrite", 77),
            ("writes", 53),
        ]);
        let lines = cache_idle_hint(&r, 0);
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(lines[0].contains("Why uncached") && lines[0].contains("334"));
        assert!(lines[0].contains("not-allowed: no allow rule covers them"));
        assert!(lines[2].contains("no-rewrite"));
        assert!(
            !lines.iter().any(|l| l.contains("writes")),
            "only the top 3"
        );
        assert!(lines[3].contains("rma setup --allow-reads"));
    }

    #[test]
    fn idle_cache_hint_is_silent_with_hits_or_no_data() {
        assert!(cache_idle_hint(&reasons(&[("not-allowed", 5)]), 1).is_empty());
        assert!(cache_idle_hint(&[], 0).is_empty());
        // Nothing to fix when the calls simply write.
        let lines = cache_idle_hint(&reasons(&[("writes", 5)]), 0);
        assert_eq!(lines.len(), 1);
    }
}
