//! `rma chat`: the terminal side of [`rma_collab`] (docs/COLLABORATION.md).

// What is said here goes through `out`: with the box open, a line printed straight to the
// terminal would land in the middle of the panel.
macro_rules! println {
    () => { out::line(format_args!("")) };
    ($($a:tt)*) => { out::line(format_args!($($a)*)) };
}
macro_rules! print {
    ($($a:tt)*) => { out::part(format_args!($($a)*)) };
}
macro_rules! eprintln {
    ($($a:tt)*) => { out::err(format_args!($($a)*)) };
}

mod extra;
mod live;
pub mod mcp;
mod out;
mod render;
mod screen;

use crate::chat::live::{say, took, Mark};
use crate::chat::screen::{Act, Look, Screen};
use crate::{markdown, ui};
use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use rma_collab::activity::Activity;
use rma_collab::ask::Ask;
use rma_collab::bridge::Bridge;
use rma_collab::command::{self, mode_name, Command, Filter};
use rma_collab::context::{
    notes_start, parse_reply, Context as Shared, Entry, Note, TaskState, Topic,
};
use rma_collab::engine::{self, Engine, Event, Queued};
use rma_collab::message::{Kind, Message, FUSION, USER};
use rma_collab::privacy::printable;
use rma_collab::prompt::Task;
use rma_collab::store::{self, RunStatus, Store};
use rma_core::config::{AdapterKind, AgentAccess, CollabMode, CollaborationConfig, Notify};
use rma_core::{paths, Config};
use std::collections::{BTreeSet, VecDeque};
use std::io::{BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Args, Clone, Default)]
pub struct StartOpts {
    /// Optional title for a new conversation.
    #[arg(long)]
    title: Option<String>,
    /// Agents that take part (default: every enabled one that is installed).
    #[arg(long, value_delimiter = ',')]
    agents: Vec<String>,
    /// independent, collaborative, debate, directed, moderator, team or fusion.
    #[arg(long)]
    mode: Option<String>,
    /// Most rounds per discussion.
    #[arg(long)]
    rounds: Option<u32>,
    /// Most turns a team takes for a goal before it asks (/team, --mode team).
    #[arg(long)]
    turns: Option<u32>,
    /// Permission rule for Claude Code in this conversation, e.g. "Bash(npm test *)".
    /// Can be repeated.
    #[arg(long)]
    allow: Vec<String>,
    /// Go on without waiting for /round (the default; overrides the config).
    #[arg(long)]
    auto: bool,
    /// Wait for /round after every round.
    #[arg(long, conflicts_with = "auto")]
    step: bool,
    /// Replace e-mails, phones, ids, IPs and [collaboration.privacy] terms in what is sent.
    #[arg(long)]
    anonymize: bool,
    /// What Claude Code and Codex may do in this project. full: what they do on their own;
    /// read: only read files; none: only talk. Default: each agent's `access` (full).
    #[arg(long, value_enum)]
    access: Option<Access>,
    /// Model of an agent in this conversation, e.g. claude=opus or codex=gpt-6.3-astra.
    /// Can be repeated. In the chat: /model.
    #[arg(long, value_name = "AGENT=MODEL")]
    model: Vec<String>,
    /// How hard an agent thinks in this conversation, e.g. codex=high (low, medium, high,
    /// xhigh, max). Can be repeated. In the chat: /effort.
    #[arg(long, value_name = "AGENT=LEVEL")]
    effort: Vec<String>,
}

/// `--model` and `--effort`: kept with the conversation, as `/model` and `/effort` do.
fn choose(s: &Store, o: &StartOpts) -> Result<()> {
    let agents = s.meta()?.agents;
    let mut picks = vec![];
    for (flag, list, model) in [("--model", &o.model, true), ("--effort", &o.effort, false)] {
        for p in list {
            let Some((a, v)) = p.split_once('=') else {
                bail!("{flag} {p:?}: write it as agent=value, e.g. {flag} codex=high");
            };
            let a = a.trim();
            if !agents.iter().any(|x| x == a) {
                bail!(
                    "{flag}: {a:?} is not in this conversation ({})",
                    agents.join(", ")
                );
            }
            picks.push((a.to_string(), v.trim().to_string(), model));
        }
    }
    if picks.is_empty() {
        return Ok(());
    }
    let _guard = s.engine_lock()?;
    s.update_meta(|m| {
        for (a, v, model) in &picks {
            let c = m.models.entry(a.clone()).or_default();
            let v = if v.eq_ignore_ascii_case("default") {
                ""
            } else {
                v
            };
            if *model {
                c.model = v.into();
            } else {
                c.effort = v.into();
            }
        }
        m.models.retain(|_, c| !c.is_empty());
    })?;
    for (a, ..) in &picks {
        s.update_agent(a, |st| st.used = Default::default())?;
    }
    Ok(())
}

#[derive(Clone, Copy, ValueEnum)]
enum Access {
    None,
    Read,
    Full,
}

#[derive(Subcommand)]
pub enum ChatAction {
    /// Run one line (a message or a /command) and exit. For scripts.
    Send {
        /// Conversation (id or prefix; "last"). Default: a new one.
        #[arg(long, short)]
        session: Option<String>,
        /// Stop when stdin closes; messages are signed with this origin (rma mcp --team).
        #[arg(long, hide = true)]
        tied: Option<String>,
        /// Print new messages as JSON lines.
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        opts: StartOpts,
        #[arg(required = true, trailing_var_arg = true)]
        line: Vec<String>,
    },
    /// Conversations on this machine.
    List,
    /// Print messages. Filters: from= to= round= run= type= last=
    Show {
        /// Default: the last one.
        #[arg(long, short)]
        session: Option<String>,
        filters: Vec<String>,
    },
    /// Write a conversation as Markdown, or JSON with --json.
    Export {
        session: Option<String>,
        #[arg(long)]
        json: bool,
        #[arg(long, short)]
        output: Option<PathBuf>,
    },
    /// Print a prompt with the conversation, to paste into a chat rma can't reach.
    Prompt {
        /// Write Markdown to a new private file.
        #[arg(long, short)]
        output: Option<PathBuf>,
        /// Name the answer will be signed with (e.g. chatgpt).
        agent: String,
        #[arg(long, short)]
        session: Option<String>,
    },
    /// Add an answer from outside ("-" reads stdin).
    Import {
        agent: String,
        file: PathBuf,
        #[arg(long, short)]
        session: Option<String>,
        /// Message it answers.
        #[arg(long)]
        reply_to: Option<String>,
        /// Message type (agent_response, critique, evidence, …).
        #[arg(long = "type")]
        kind: Option<String>,
        /// Where it comes from, e.g. "ChatGPT Web".
        #[arg(long)]
        origin: Option<String>,
    },
    /// Local HTTP endpoint (127.0.0.1, token required) for programs that carry messages.
    Serve {
        /// New private file for the bearer token. Grants complete history access.
        #[arg(long)]
        token_file: PathBuf,
        #[arg(long, short)]
        session: Option<String>,
        /// 0: any free port.
        #[arg(long, default_value_t = 0)]
        port: u16,
    },
    /// New conversation from a checkpoint (without a name: list them).
    Restore {
        session: String,
        checkpoint: Option<String>,
    },
    /// Delete a conversation from this machine.
    Delete {
        session: String,
        #[arg(long)]
        yes: bool,
    },
}

/// `rma one`: fusion mode under a name to remember.
pub fn one(mut opts: StartOpts, resume: Option<Option<String>>, text: &str) -> Result<i32> {
    opts.mode = Some("fusion".into());
    if text.is_empty() {
        return run(None, opts, resume);
    }
    let cfg = Config::load()?.collaboration;
    let (s, cfg) = match resume {
        Some(id) => reopen(id.as_deref(), cfg, &opts)?,
        None => start(cfg, &opts)?,
    };
    let r = one_shot(s, cfg, text, false, &opts.allow, None);
    let closed = rma_collab::adapter::finish();
    // What went wrong first is what to tell.
    let code = r?;
    closed?;
    Ok(code)
}

fn root() -> PathBuf {
    paths::chats_dir()
}

fn open(session: Option<&str>) -> Result<Store> {
    let id = store::resolve(&root(), session.filter(|s| *s != "last"))?;
    Store::open(&root(), &id)
}

pub fn run(
    action: Option<ChatAction>,
    opts: StartOpts,
    resume: Option<Option<String>>,
) -> Result<i32> {
    let r = act(action, opts, resume);
    // An agent's CLI may still be closing the session it answered in.
    let closed = rma_collab::adapter::finish();
    // What went wrong first is what to tell.
    let code = r?;
    closed?;
    Ok(code)
}

fn act(action: Option<ChatAction>, opts: StartOpts, resume: Option<Option<String>>) -> Result<i32> {
    // Unlike the hooks: a broken config must not silently change what is sent where.
    let cfg = Config::load()?.collaboration;
    let r = root();
    std::thread::spawn(move || store::sweep_tmp(&r));
    match action {
        None => {
            let (s, cfg, first) = match resume {
                Some(id) => {
                    let (s, cfg) = reopen(id.as_deref(), cfg, &opts)?;
                    (s, cfg, None)
                }
                None => match go_on(&opts, &cfg)? {
                    Some(id) => {
                        let (s, cfg) = reopen(Some(&id), cfg, &opts)?;
                        (s, cfg, Some("/resume".to_string()))
                    }
                    None => {
                        let (s, cfg) = start(cfg, &opts)?;
                        (s, cfg, None)
                    }
                },
            };
            interactive(s, cfg, &opts.allow, first)
        }
        Some(ChatAction::Send {
            session,
            tied,
            json,
            opts,
            line,
        }) => {
            let (s, cfg) = match session {
                Some(id) => reopen(Some(&id), cfg, &opts)?,
                None => start(cfg, &opts)?,
            };
            one_shot(s, cfg, &line.join(" "), json, &opts.allow, tied)
        }
        Some(ChatAction::List) => {
            let all = store::list(&root());
            if all.is_empty() {
                println!("no conversations yet: start one with `rma chat`");
            }
            for m in all {
                println!(
                    "{}  {}  {}  {}",
                    ui::bold(&m.id),
                    ui::dim(&m.updated),
                    m.agents.join(","),
                    printable(&m.title)
                );
            }
            Ok(0)
        }
        Some(ChatAction::Show { session, filters }) => {
            let f = Filter::parse(&filters.join(" "))?;
            let s = open(session.as_deref())?;
            for m in f.apply(&s.messages()?) {
                print_message(m);
            }
            Ok(0)
        }
        Some(ChatAction::Export {
            session,
            json,
            output,
        }) => {
            let s = open(session.as_deref())?;
            let text = if json {
                s.export_json()?
            } else {
                s.export_markdown()?
            };
            match output {
                Some(p) => write_new(&p, &text)?,
                None if std::io::stdout().is_terminal() => println!("{}", printable(&text)),
                None => println!("{text}"),
            }
            Ok(0)
        }
        Some(ChatAction::Prompt {
            agent,
            session,
            output,
        }) => {
            let s = open(session.as_deref())?;
            let text = engine::export_prompt(&s, &cfg, &agent, Task::Build)?;
            if let Some(p) = output {
                write_new(&p, &text)?;
            } else {
                println!("{}", printable(&text));
            }
            Ok(0)
        }
        Some(ChatAction::Import {
            agent,
            file,
            session,
            reply_to,
            kind,
            origin,
        }) => {
            let s = open(session.as_deref())?;
            let kind = kind.map(|k| k.parse::<Kind>()).transpose()?;
            import(&s, &cfg, &agent, &file, kind, reply_to, origin)?;
            Ok(0)
        }
        Some(ChatAction::Serve {
            session,
            port,
            token_file,
        }) => {
            let s = open(session.as_deref())?;
            if !cfg.enabled {
                bail!("collaboration disabled");
            }
            let l = std::net::TcpListener::bind(("127.0.0.1", port))?;
            let token = rma_core::transport::new_token();
            write_new(&token_file, &token)?;
            println!(
                "conversation {} on http://{} (Ctrl-C to stop)",
                s.id(),
                l.local_addr()?
            );
            std::io::stdout().flush()?;
            Bridge {
                run_here: run_here(&cfg)?,
                store: s,
                cfg,
                token,
            }
            .serve(l)?;
            Ok(0)
        }
        Some(ChatAction::Restore {
            session,
            checkpoint,
        }) => {
            let s = open(Some(&session))?;
            match checkpoint {
                None => {
                    for c in s.checkpoints() {
                        println!("{c}");
                    }
                }
                Some(c) => {
                    let n = s.restore(&root(), &c)?;
                    println!("new conversation {0}: rma chat --resume {0}", n.id());
                }
            }
            Ok(0)
        }
        Some(ChatAction::Delete { session, yes }) => delete(&session, yes),
    }
}

fn delete(session: &str, yes: bool) -> Result<i32> {
    let s = open(Some(session))?;
    let m = s.meta()?;
    if !yes {
        println!(
            "{} {:?}: {} messages, {} checkpoints. Delete with --yes (rma chat export keeps a copy).",
            m.id,
            m.title,
            s.messages()?.len(),
            s.checkpoints().len()
        );
        return Ok(1);
    }
    let mut left = vec![];
    for a in &m.agents {
        if let Some(n) = s.agent(a)?.native_session {
            left.push(format!("{a} {n}"));
        }
    }
    drop(s);
    store::delete(&root(), &m.id)?;
    println!("deleted {}", m.id);
    if !left.is_empty() {
        println!(
            "The agents' own CLIs keep their transcripts (in ~/.claude/projects, ~/.codex/sessions), \
             last sessions: {}",
            left.join(", ")
        );
    }
    Ok(0)
}

// ---------------------------------------------------------------- start

fn on_path(bin: &str) -> bool {
    let p = Path::new(bin);
    if p.components().count() > 1 {
        return p.exists();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let found = std::env::split_paths(&path).any(|d| {
        d.join(bin).is_file() || (cfg!(windows) && d.join(format!("{bin}.exe")).is_file())
    });
    found
}

fn run_here(cfg: &CollaborationConfig) -> Result<Vec<String>> {
    Ok(cfg
        .resolved_agents()?
        .into_iter()
        .filter(|(_, a)| a.adapter != Some(AdapterKind::ManualBridge))
        .map(|(n, _)| n)
        .collect())
}

fn tuned(mut cfg: CollaborationConfig, o: &StartOpts) -> Result<CollaborationConfig> {
    if !cfg.enabled {
        bail!(
            "[collaboration] enabled = false in {}",
            paths::config_file().display()
        );
    }
    if let Some(r) = o.rounds {
        if !(1..=engine::HARD_MAX_ROUNDS).contains(&r) {
            bail!("choose 1 to {} rounds", engine::HARD_MAX_ROUNDS);
        }
        cfg.max_rounds = r;
    }
    if let Some(t) = o.turns {
        if !(1..=engine::HARD_MAX_TURNS).contains(&t) {
            bail!("choose 1 to {} turns", engine::HARD_MAX_TURNS);
        }
        cfg.team_max_turns = t;
    }
    if o.auto {
        cfg.require_user_approval = false;
    }
    if o.step {
        cfg.require_user_approval = true;
    }
    if o.anonymize {
        cfg.privacy.anonymize = true;
    }
    if let Some(access) = o.access {
        cfg.agents = cfg.resolved_agents()?;
        for a in cfg.agents.values_mut() {
            if matches!(
                a.adapter,
                Some(AdapterKind::ClaudeCode | AdapterKind::CodexCli)
            ) {
                a.access = match access {
                    Access::None => AgentAccess::None,
                    Access::Read => AgentAccess::Read,
                    Access::Full => AgentAccess::Full,
                };
            }
        }
    }
    Ok(cfg)
}

fn reopen(
    id: Option<&str>,
    cfg: CollaborationConfig,
    o: &StartOpts,
) -> Result<(Store, CollaborationConfig)> {
    let cfg = tuned(cfg, o)?;
    let s = open(id)?;
    if !o.agents.is_empty() && s.meta()?.agents != o.agents {
        bail!("conversation participants differ from --agents. Start a new conversation to change recipients");
    }
    if o.title.is_some() {
        bail!("--title is for new conversations");
    }
    if let Some(name) = &o.mode {
        let mode = command::parse_mode(name)?;
        let _guard = s.engine_lock()?;
        s.update_meta(|m| m.mode = mode)?;
    }
    choose(&s, o)?;
    Ok((s, cfg))
}

fn start(cfg: CollaborationConfig, o: &StartOpts) -> Result<(Store, CollaborationConfig)> {
    let cfg = tuned(cfg, o)?;
    let mode = match &o.mode {
        Some(m) => command::parse_mode(m)?,
        None => cfg.mode,
    };
    let known = cfg.resolved_agents()?;
    let mut agents = vec![];
    if o.agents.is_empty() {
        for (n, a) in known.iter().filter(|(_, a)| a.enabled) {
            let bin = match a.adapter {
                Some(AdapterKind::ClaudeCode | AdapterKind::CodexCli) if !a.binary.is_empty() => {
                    &a.binary
                }
                Some(AdapterKind::ClaudeCode) => "claude",
                Some(AdapterKind::CodexCli) => "codex",
                Some(AdapterKind::Command) => &a.command[0],
                _ => "",
            };
            if bin.is_empty() || on_path(bin) {
                agents.push(n.clone());
            } else {
                eprintln!("{} {n} left out: {bin} is not installed", ui::warn_mark());
            }
        }
    } else {
        for n in &o.agents {
            if !known.get(n).is_some_and(|a| a.enabled) {
                bail!("agent {n:?} is not configured or not enabled ([collaboration.agents.{n}])");
            }
            if !agents.contains(n) {
                agents.push(n.clone());
            }
        }
    }
    if agents.is_empty() {
        bail!("no agent to talk to: install claude or codex, or configure [collaboration.agents]");
    }
    let cwd = std::env::current_dir()?;
    let project = rma_core::cachekey::find_repo_root_fast(&cwd).unwrap_or(cwd);
    let s = Store::create(
        &root(),
        &rma_core::redact::redact(o.title.as_deref().unwrap_or_default()).0,
        mode,
        agents,
        Some(project),
    )?;
    choose(&s, o)?;
    Ok((s, cfg))
}

fn disclose(e: &Engine) -> Result<()> {
    eprintln!("Selected messages and shared context can reach these providers. Charges may apply.");
    for (a, to) in e.disclosure()? {
        eprintln!("  {a} → {}", printable(&to));
    }
    let p = &e.config().privacy;
    if p.anonymize {
        eprintln!(
            "  with e-mails, phones, ids, IPs and {} terms replaced",
            p.terms.len()
        );
    }
    let known = e.config().resolved_agents()?;
    let opens_files = e
        .store
        .meta()?
        .agents
        .iter()
        .any(|a| known.get(a).is_some_and(|c| c.access != AgentAccess::None));
    if opens_files && p.anonymize {
        eprintln!("  {} files they read are not anonymized", ui::warn_mark());
    }
    Ok(())
}

// ---------------------------------------------------------------- running

enum In {
    Line(String),
    Eof,
    Term(crossterm::event::Event),
    Event(Event),
    Idle(Result<()>),
    /// An agent called by name during a turn is through.
    Beside(String, Result<()>),
}

fn engine_with(s: Store, cfg: CollaborationConfig, tx: &Sender<In>) -> Result<Arc<Engine>> {
    let tx = tx.clone();
    let sink = move |e| {
        let _ = tx.send(In::Event(e));
    };
    Ok(Arc::new(Engine::new(s, cfg, Box::new(sink))?))
}

/// Run a command that starts agents, in its own thread.
fn launch(e: &Arc<Engine>, c: Command, tx: &Sender<In>) {
    let (e, tx) = (e.clone(), tx.clone());
    std::thread::spawn(move || {
        let r = work(&e, c);
        let _ = tx.send(In::Idle(r));
    });
}

fn work(e: &Engine, c: Command) -> Result<()> {
    let mode = e.store.meta()?.mode;
    // In a debate or a team, questions between agents are part of the work.
    let hands = match &c {
        Command::Say(_) => !matches!(mode, CollabMode::Debate | CollabMode::Team),
        Command::Think(_)
        | Command::Direct { .. }
        | Command::Ask { .. }
        | Command::Reply { .. }
        | Command::Resume
        | Command::GoOn(_) => true,
        _ => false,
    };
    let since = e.store.messages()?.len();
    run_command(e, c, mode)?;
    if hands {
        e.hand_off(since)?;
    }
    Ok(())
}

fn run_command(e: &Engine, c: Command, mode: CollabMode) -> Result<()> {
    match c {
        Command::Say(t) if mode == CollabMode::Directed => {
            // The agent the user last spoke to.
            let ms = e.store.messages()?;
            let last = ms
                .iter()
                .rev()
                .find(|m| {
                    m.sender == USER && m.recipients.len() == 1 && m.kind != Kind::ContextUpdate
                })
                .map(|m| m.recipients[0].clone())
                .context("directed mode: name the agent first, with /<agent> <message>")?;
            e.direct(&last, None, false, &t)
        }
        Command::Say(t) => e.discuss(mode, &t, false),
        Command::All(t) => e.discuss(
            if matches!(
                mode,
                CollabMode::Directed | CollabMode::Team | CollabMode::Fusion
            ) {
                CollabMode::Debate
            } else if mode == CollabMode::Room {
                CollabMode::Collaborative
            } else {
                mode
            },
            &t,
            true,
        ),
        Command::Debate(t) => e.discuss(CollabMode::Debate, &t, false),
        Command::Team(t) => e.team(&t),
        Command::Think(t) => e.fuse(&t),
        Command::Direct { agent, text } => e.direct(&agent, None, false, &text),
        Command::Ask { agent, about, text } => e.direct(&agent, about.as_deref(), true, &text),
        Command::Reply { id, text } => e.reply(&id, &text),
        Command::Round => e.round(),
        Command::Resume => e.resume(),
        Command::GoOn(agents) => agents.iter().try_for_each(|a| e.go_on(a)),
        Command::Summary => e.summary(),
        c => bail!("{c:?} does not run agents"),
    }
}

fn one_shot(
    s: Store,
    cfg: CollaborationConfig,
    line: &str,
    json: bool,
    allow: &[String],
    tied: Option<String>,
) -> Result<i32> {
    let (tx, rx) = mpsc::channel();
    let e = engine_with(s, cfg, &tx)?;
    for r in allow {
        e.allow(r)?;
    }
    let c = command::parse(line, &e.store.meta()?.agents)?;
    if !c.runs_agents() {
        local(&e, c)?;
        return Ok(0);
    }
    disclose(&e)?;
    if let Some(via) = tied {
        let _ = e.via.set(via);
        let control = e.control.clone();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
            // Again and again: starting an operation clears the flag.
            loop {
                control.cancel.store(true, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        });
    }
    launch(&e, c, &tx);
    let mut code = 0;
    loop {
        match rx.recv()? {
            In::Event(Event::Message(m)) if json => println!("{}", serde_json::to_string(&m)?),
            In::Event(Event::Message(m)) => print_live(&m),
            In::Event(ev) => {
                if matches!(ev, Event::Failed { .. }) {
                    code = 1;
                }
                if let Some(l) = event_line(&ev) {
                    eprintln!("{l}");
                }
            }
            In::Idle(r) => {
                r?;
                // A team works around an agent that fails; what counts is the goal.
                if let Some(run) = e.store.meta()?.run {
                    if run.mode == CollabMode::Team {
                        code = i32::from(run.status != RunStatus::Done);
                    }
                }
                eprintln!("{}", ui::dim(&format!("conversation {}", e.store.id())));
                return Ok(code);
            }
            In::Line(_) | In::Eof | In::Term(_) | In::Beside(..) => {}
        }
    }
}

/// A conversation here that the terminal closed on: offered before starting another.
fn go_on(o: &StartOpts, cfg: &CollaborationConfig) -> Result<Option<String>> {
    let tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if !tty || o.title.is_some() {
        return Ok(None);
    }
    let cwd = std::env::current_dir()?;
    let project = rma_core::cachekey::find_repo_root_fast(&cwd).unwrap_or(cwd);
    let Some((m, working)) = store::cut_off(&root(), &project) else {
        return Ok(None);
    };
    // `rma one` goes on with `rma one`, `rma chat` with `rma chat`.
    let want = match &o.mode {
        Some(name) => command::parse_mode(name)?,
        None => cfg.mode,
    };
    let fusion = |m: CollabMode| m == CollabMode::Fusion;
    if fusion(m.mode) != fusion(want) || (!o.agents.is_empty() && o.agents != m.agents) {
        return Ok(None);
    }
    let during = if working.is_empty() {
        "between two turns".to_string()
    } else {
        format!("while {} worked", working.join(" and "))
    };
    let title = if m.title.is_empty() { &m.id } else { &m.title };
    print!(
        "{} the last conversation here was cut off {during}:\n  {}\nGo on with it? [Y/n] ",
        ui::warn_mark(),
        ui::bold(&printable(title))
    );
    std::io::stdout().flush()?;
    let mut a = String::new();
    std::io::stdin().read_line(&mut a)?;
    let a = a.trim().to_lowercase();
    Ok(matches!(a.as_str(), "" | "y" | "yes" | "s" | "sim").then_some(m.id))
}

fn interactive(
    s: Store,
    cfg: CollaborationConfig,
    allow: &[String],
    first: Option<String>,
) -> Result<i32> {
    let (tx, rx) = mpsc::channel();
    let e = engine_with(s, cfg, &tx)?;
    for r in allow {
        e.allow(r)?;
    }
    let tty = std::io::stdin().is_terminal();
    let meta = e.store.meta()?;
    let title = if meta.mode == CollabMode::Fusion {
        "rma one"
    } else {
        "rma chat"
    };
    if tty && ui::enabled() {
        header(&e, title)?;
    } else {
        println!("{title} {} · /help for commands", e.store.id());
        disclose(&e)?;
    }
    let mut old = e.store.messages()?;
    if meta.mode == CollabMode::Fusion {
        old.retain(|m| m.sender == USER || m.sender == FUSION);
    }
    if !old.is_empty() {
        println!(
            "\n{}",
            ui::dim(&format!("{} messages so far; the last ones:", old.len()))
        );
        for m in old.iter().rev().take(3).rev() {
            print_message(m);
        }
    }
    let said = old
        .iter()
        .filter(|m| m.sender == USER)
        .map(|m| m.content.clone())
        .collect();
    let look = Look {
        reduced_motion: e.config().screen.reduced_motion,
    };
    let notify = e.config().screen.notify;
    let mut screen = Screen::open(title, meta.agents, meta.project.clone(), said, look)?;
    let mut foot = Foot {
        items: e.config().screen.status_line.clone(),
        stale: true,
    };
    let mut focus = Focus::default();
    let boxed = screen.is_some();
    e.control.asking.store(boxed, Ordering::SeqCst);
    let mut asks: VecDeque<Ask> = VecDeque::new();
    // Agents in a turn now, and those called by name beside the others' work.
    let mut working: BTreeSet<String> = BTreeSet::new();
    let mut beside: BTreeSet<String> = BTreeSet::new();
    // An agent its sandbox keeps off the network, until the user answers.
    let mut walled: Option<String> = None;
    let mut quiet = Quiet::default();
    let input = tx.clone();
    let keys = Arc::new(extra::Keys::default());
    let reader = keys.clone();
    std::thread::spawn(move || {
        if boxed {
            while let Ok(ev) = reader.next() {
                if input.send(In::Term(ev)).is_err() {
                    return;
                }
            }
        }
        for l in std::io::stdin().lock().lines() {
            let Ok(l) = l else { break };
            if input.send(In::Line(l)).is_err() {
                return;
            }
        }
        let _ = input.send(In::Eof);
    });
    let mut redirect = None;
    let mut work = Work::default();
    let mut busy = false;
    let mut stopping = false;
    let mut eof = false;
    // Turns the closed terminal cut off: said once, then they are history.
    let cut: Vec<String> = e
        .store
        .meta()?
        .agents
        .into_iter()
        .filter(|a| e.store.agent(a).is_ok_and(|st| st.working.is_some()))
        .collect();
    for a in &cut {
        e.store.update_agent(a, |st| st.working = None)?;
    }
    if !cut.is_empty() && first.is_none() {
        println!(
            "{} cut off while {} worked: /resume goes on where it stopped",
            ui::warn_mark(),
            cut.join(" and ")
        );
    }
    // Going on after a closed terminal: the run where there was one, else the turns cut off.
    let run_open = e
        .store
        .meta()?
        .run
        .is_some_and(|r| r.status == RunStatus::Open);
    let (first, go_on) = match first {
        Some(_) if !run_open && !cut.is_empty() => (None, Some(Command::GoOn(cut.clone()))),
        f => (f, None),
    };
    let mut waiting: VecDeque<String> = first.into_iter().collect();
    // What was typed and not sent when the terminal closed comes back.
    let typed = e.store.typed();
    if let Some(s) = screen.as_mut().filter(|_| !typed.is_empty()) {
        s.retype(&typed);
    }
    let mut saved = typed;
    // And what was sent and read by no agent yet.
    if let Some(s) = &mut screen {
        s.queued(shown_queue(&e.queued()));
    }
    prompt(&e, &mut screen, false, &mut foot, true)?;
    if let Some(c) = go_on {
        busy = true;
        work = Work::begin(&e)?;
        launch(&e, c, &tx);
        foot.stale = true;
        prompt(&e, &mut screen, busy, &mut foot, true)?;
    }
    // Taken from the channel to see whether more keys come, and not handled yet.
    let mut ahead: Option<In> = None;
    loop {
        // Drawn when something happens and, while they work, once a second: only the clock
        // and the spinner are written then, so that text selected above stays selected.
        let got = match (ahead.take(), screen.as_ref().and_then(Screen::wait)) {
            (Some(x), _) => Ok(x),
            (None, Some(d)) => rx.recv_timeout(d),
            (None, None) => rx.recv().map_err(RecvTimeoutError::from),
        };
        let got = match got {
            Ok(x) => x,
            Err(RecvTimeoutError::Timeout) => {
                if let Some(s) = &mut screen {
                    s.tick()?;
                }
                continue;
            }
            Err(x) => return Err(x.into()),
        };
        let key = matches!(got, In::Term(_));
        foot.stale |= !key && !matches!(got, In::Event(Event::Activity { .. }));
        match got {
            In::Event(Event::Message(m)) => {
                let details = screen.as_ref().is_some_and(|s| s.details);
                let hidden = quiet.hides(&e, &Event::Message(m.clone()));
                if let Some(s) = &mut screen {
                    s.said(&m.sender);
                }
                if focus.on && !details {
                    if !hidden {
                        focus.keep(*m);
                    }
                } else if !hidden || details {
                    print_live(&m);
                }
            }
            In::Event(Event::Ask(a)) => {
                if asks.is_empty() {
                    print_ask(&a, &mut screen);
                    extra::call(notify, "an agent asks for permission");
                }
                asks.push_back(*a);
            }
            In::Event(Event::Walled { agent, command }) => {
                print_walled(&agent, &command, &mut screen, asks.is_empty());
                extra::call(notify, "an agent asks for permission");
                walled = Some(agent);
            }
            In::Beside(agent, r) => {
                beside.remove(&agent);
                if let Err(x) = r {
                    println!("{} {agent}: {x:#}", ui::fail_mark());
                }
                if !boxed {
                    prompt(&e, &mut screen, busy, &mut foot, false)?;
                }
            }
            In::Event(Event::Queue(q)) => {
                if let Some(s) = &mut screen {
                    s.queued(shown_queue(&q));
                }
            }
            In::Event(Event::Activity { agent, what }) => {
                let hidden = !quiet.aloud(&agent);
                let l = on_activity(&mut screen, &agent, &what, hidden);
                if let Some(l) = l {
                    println!("{l}");
                }
            }
            In::Event(ev) => {
                if let Event::Started { agent, aloud } = &ev {
                    working.insert(agent.clone());
                    quiet.begins(&e, agent, *aloud);
                }
                if let Event::Finished { agent, .. } | Event::Failed { agent, .. } = &ev {
                    working.remove(agent);
                    let front = asks.front().cloned();
                    asks.retain(|a| &a.agent != agent);
                    if asks.front() != front.as_ref() {
                        unpin(&mut screen);
                        if let Some(a) = asks.front() {
                            print_ask(a, &mut screen);
                        }
                    }
                }
                let details = screen.as_ref().is_some_and(|s| s.details);
                let routine = matches!(
                    ev,
                    Event::Round { .. } | Event::Step { .. } | Event::Finished { .. }
                );
                let hidden = (quiet.hides(&e, &ev) || focus.on && routine) && !details;
                let l = on_screen(&mut screen, &ev, &mut focus);
                if let Some(l) = l.filter(|_| !hidden) {
                    println!("{l}");
                }
            }
            In::Term(ev) => match screen.as_mut().and_then(|s| s.on(ev)) {
                Some(Act::Send(t))
                    if asks.is_empty() && walled.is_some() && yes_no(&t).is_some() =>
                {
                    if let (Some(a), Some(yes)) = (walled.take(), yes_no(&t)) {
                        answer_walled(&e, &a, yes)?;
                    }
                    unpin(&mut screen);
                }
                Some(Act::Send(t)) => {
                    match asks.front().and_then(|a| Reply::parse(&t, a)) {
                        Some(Reply::NotOffered) => println!(
                            "{}",
                            ui::dim("this command can't be allowed for good: y, all or n")
                        ),
                        Some(r) => {
                            if let Some(a) = asks.pop_front() {
                                reply(&e, &a, r)?;
                            }
                            unpin(&mut screen);
                            // The answer may cover the others too.
                            while let Some(a) = asks.pop_front() {
                                if !e.permit(&a)? {
                                    print_ask(&a, &mut screen);
                                    asks.push_front(a);
                                    break;
                                }
                            }
                        }
                        None => {
                            println!();
                            if t.starts_with('/') && t.lines().count() == 1 {
                                println!("{}", ui::dim(&printable(&t)));
                            }
                            // What waits for the agents is shown over the box until they read it.
                            let waits = busy
                                && matches!(
                                    command::parse(&t, &e.store.meta()?.agents),
                                    Ok(Command::Say(_) | Command::Direct { .. })
                                );
                            if !t.starts_with('/') && !waits {
                                print_typed(&t);
                            }
                            waiting.push_back(t);
                        }
                    }
                }
                Some(Act::Interrupt) if busy && !stopping => {
                    stopping = true;
                    redirect = None;
                    local(&e, Command::Stop)?;
                }
                Some(Act::Details) => {
                    if let Some(s) = &mut screen {
                        s.details = !s.details;
                        println!(
                            "{}",
                            ui::dim(if s.details {
                                "every step is shown from now on"
                            } else {
                                "only results are shown from now on"
                            })
                        );
                    }
                }
                Some(Act::Tasks) => {
                    if let Some(s) = &mut screen {
                        s.open_tasks = !s.open_tasks;
                    }
                }
                Some(Act::Redraw) => {
                    if let Some(s) = &mut screen {
                        s.redraw();
                    }
                }
                Some(Act::Unqueue) => {
                    if let (Some(s), Some(q)) = (&mut screen, e.unqueue()?) {
                        s.retype(&as_typed(&q));
                        // Not in both places until the event comes.
                        s.queued(shown_queue(&e.queued()));
                    }
                }
                Some(Act::Editor) => {
                    if let Some(s) = &mut screen {
                        let text = s.typed().to_string();
                        let dir = e.store.tmp_dir();
                        let _quiet = keys.pause();
                        match s.lend(|| extra::edit(&dir, &text))? {
                            Ok(t) => s.retype(&t),
                            Err(x) => println!("{} {x:#}", ui::fail_mark()),
                        }
                    }
                }
                Some(Act::Interrupt | Act::Quit) => waiting.push_back("/quit".into()),
                Some(Act::Edited) | None => {}
            },
            In::Idle(r) => {
                let stopped =
                    std::mem::take(&mut stopping) || e.control.cancel.load(Ordering::SeqCst);
                busy = false;
                asks.clear();
                if let Some(s) = &mut screen {
                    if !s.tasks.is_empty() {
                        println!("\n{}", s.tasks.join("\n"));
                    }
                    s.idle();
                    // Still unanswered: it stays in sight.
                    if let Some(a) = &walled {
                        pin_walled(a, s);
                    }
                }
                let failed = r.is_err();
                if let Err(x) = r {
                    println!("{} {x:#}", ui::fail_mark());
                }
                if focus.on {
                    focus.show();
                }
                if boxed && !failed && redirect.is_none() {
                    work.end(&e, notify)?;
                }
                // Written too late for any turn of this work: it begins the next one. After
                // a stop it goes back to the box, to be changed or dropped.
                let late = if redirect.is_none() && waiting.is_empty() {
                    e.take_queue()?
                } else {
                    vec![]
                };
                if let Some(s) = &mut screen {
                    s.queued(vec![]);
                }
                if stopped || failed {
                    if let Some(s) = screen.as_mut().filter(|_| !late.is_empty()) {
                        let mut all: Vec<String> = late.iter().map(as_typed).collect();
                        all.extend(Some(s.typed().to_string()).filter(|t| !t.is_empty()));
                        s.retype(&all.join("\n"));
                    }
                } else {
                    // Those for everyone are one message; one for an agent is its own.
                    let (all, own): (Vec<_>, Vec<_>) = late.iter().partition(|q| q.to.is_none());
                    let all: Vec<&str> = all.iter().map(|q| q.text.as_str()).collect();
                    if !all.is_empty() {
                        waiting.push_back(all.join("\n\n"));
                    }
                    waiting.extend(own.into_iter().map(as_typed));
                }
                if let Some(command) = redirect.take() {
                    busy = true;
                    work = Work::begin(&e)?;
                    launch(&e, command, &tx);
                } else if !boxed {
                    prompt(&e, &mut screen, busy, &mut foot, false)?;
                }
            }
            In::Eof => eof = true,
            In::Line(l) => waiting.push_back(l),
        }
        // Kept as it is typed: a terminal that closes doesn't take it away.
        if let Some(s) = &screen {
            if s.typed() != saved {
                saved = s.typed().to_string();
                e.store.save_typed(&saved);
            }
        }
        // Someone typing acts at once; a script's lines run one after the other.
        while !waiting.is_empty() && (tty || !busy) {
            let l = waiting.pop_front().unwrap_or_default();
            if l.trim().is_empty() {
                continue;
            }
            // Without the box: the answer to the network question comes as a line.
            if let Some(yes) = yes_no(&l).filter(|_| asks.is_empty()) {
                if let Some(a) = walled.take() {
                    answer_walled(&e, &a, yes)?;
                    continue;
                }
            }
            let c = match command::parse(&l, &e.store.meta()?.agents) {
                Ok(Command::Quit) => {
                    if busy {
                        e.control.cancel.store(true, Ordering::SeqCst);
                        while !matches!(rx.recv()?, In::Idle(_)) {}
                    }
                    drop(screen);
                    farewell(&e);
                    return Ok(0);
                }
                Ok(c) => c,
                Err(x) => {
                    println!("{} {x:#}", ui::fail_mark());
                    continue;
                }
            };
            let r = match c {
                // With the box it waits in sight, to be changed until somebody reads it.
                Command::Say(t) if busy && boxed => e.queue(None, &t),
                Command::Say(t) if busy => e.post_to_all(&t).map(|m| {
                    println!(
                        "{}",
                        ui::dim(&format!(
                            "  noted: they read it when their next turn begins ({})",
                            m.id
                        ))
                    )
                }),
                // Called by name while the others work: it answers now if it is free.
                Command::Direct { agent, text } if busy => {
                    let taken = working.contains(&agent) || beside.contains(&agent);
                    if taken && boxed {
                        e.queue(Some(&agent), &text)
                    } else if taken {
                        e.post_user(std::slice::from_ref(&agent), Kind::UserMessage, None, &text)
                            .map(|m| {
                                println!(
                                    "{}",
                                    ui::dim(&format!(
                                        "  noted: {agent} reads it when its turn is over ({})",
                                        m.id
                                    ))
                                )
                            })
                    } else {
                        beside.insert(agent.clone());
                        let (e, tx) = (e.clone(), tx.clone());
                        std::thread::spawn(move || {
                            let r = e.direct_beside(&agent, &text);
                            let _ = tx.send(In::Beside(agent, r));
                        });
                        Ok(())
                    }
                }
                c @ (Command::Direct { .. }
                | Command::Ask { .. }
                | Command::Reply { .. }
                | Command::Debate(_)
                | Command::Team(_)
                | Command::Think(_))
                    if busy =>
                {
                    e.control.cancel.store(true, Ordering::SeqCst);
                    redirect = Some(c);
                    println!("Stopping the current turn to redirect the conversation");
                    Ok(())
                }
                Command::Stop if busy => {
                    redirect = None;
                    local(&e, Command::Stop)
                }
                c if c.runs_agents() && busy => {
                    println!("the agents are working: /pause or /stop first");
                    Ok(())
                }
                c if c.runs_agents() => {
                    busy = true;
                    work = Work::begin(&e)?;
                    launch(&e, c, &tx);
                    Ok(())
                }
                Command::Focus => {
                    focus.on = !focus.on;
                    println!(
                        "{}",
                        ui::dim(if focus.on {
                            "only your request, a line of what was done and the answer from now on"
                        } else {
                            "everything they say is shown from now on"
                        })
                    );
                    if focus.on && !busy {
                        focus.last(&e)?;
                    }
                    Ok(())
                }
                Command::StatusLine(items) => foot.choose(items),
                Command::Status => {
                    extra::status(&e, screen.as_ref().map(|s| &s.context)).map(|t| println!("{t}"))
                }
                Command::Transcript => {
                    let text = extra::transcript(&e)?;
                    match &mut screen {
                        Some(s) => {
                            let _quiet = keys.pause();
                            s.lend(|| extra::page(&text))?
                        }
                        None => {
                            println!("{text}");
                            Ok(())
                        }
                    }
                }
                Command::Pause | Command::Stop if !busy => {
                    println!("nothing is running");
                    Ok(())
                }
                c => local(&e, c),
            };
            if let Err(x) = r {
                println!("{} {x:#}", ui::fail_mark());
            }
            if !busy && !boxed {
                prompt(&e, &mut screen, busy, &mut foot, false)?;
            }
        }
        if boxed {
            // Keys held down or pasted are drawn once.
            if key {
                ahead = rx.try_recv().ok();
            }
            let now = key && !matches!(ahead, Some(In::Term(_)));
            prompt(&e, &mut screen, busy, &mut foot, now)?;
        }
        if eof && !busy && waiting.is_empty() {
            farewell(&e);
            return Ok(0);
        }
    }
}

fn farewell(e: &Engine) {
    // Nothing left half done: its builds and downloads are of no more use.
    let open = e
        .store
        .meta()
        .is_ok_and(|m| m.run.is_some_and(|r| r.status != RunStatus::Done));
    if !open {
        e.store.clear_tmp();
    }
    println!(
        "{}",
        ui::dim(&format!(
            "continue with: {} --resume {}",
            if e.store.meta().is_ok_and(|m| m.mode == CollabMode::Fusion) {
                "rma one"
            } else {
                "rma chat"
            },
            e.store.id()
        ))
    );
}

/// What the user says to a permission question.
enum Reply {
    Yes,
    Always,
    Everything,
    No,
    /// "Always" to a command no rule can speak for.
    NotOffered,
}

impl Reply {
    fn parse(t: &str, a: &Ask) -> Option<Reply> {
        Some(match t.trim().to_lowercase().as_str() {
            "y" | "yes" | "s" | "sim" => Reply::Yes,
            "a" | "always" | "sempre" if a.rules().is_empty() => Reply::NotOffered,
            "a" | "always" | "sempre" => Reply::Always,
            "all" | "tudo" => Reply::Everything,
            "n" | "no" | "não" | "nao" => Reply::No,
            _ => return None,
        })
    }
}

fn reply(e: &Engine, a: &Ask, r: Reply) -> Result<()> {
    match r {
        Reply::No | Reply::NotOffered => println!("{} not allowed", ui::fail_mark()),
        Reply::Yes => println!("{} allowed once", ui::ok_mark()),
        Reply::Always => {
            for r in a.rules() {
                e.allow(&r)?;
            }
            println!(
                "{} allowed in this conversation: {}",
                ui::ok_mark(),
                printable(&a.rules().join(", "))
            );
        }
        Reply::Everything => {
            e.control.trusted.store(true, Ordering::SeqCst);
            println!(
                "{} everything Claude Code asks is allowed until you leave this chat",
                ui::ok_mark()
            );
        }
    }
    a.answer(!matches!(r, Reply::No | Reply::NotOffered))
}

fn yes_no(t: &str) -> Option<bool> {
    match t.trim().to_lowercase().as_str() {
        "y" | "yes" | "s" | "sim" => Some(true),
        "n" | "no" | "não" | "nao" => Some(false),
        _ => None,
    }
}

/// Codex's sandbox has no network: adb, `flutter test` and local servers fail in it.
fn print_walled(agent: &str, command: &str, screen: &mut Option<Screen>, pin: bool) {
    println!(
        "\n{} {agent}'s sandbox kept this from the network and local ports:\n  {}\n  {}",
        ui::yellow("?"),
        printable(command),
        ui::dim("adb, flutter test, local servers and downloads fail there")
    );
    if let Some(s) = screen.as_mut().filter(|_| pin) {
        pin_walled(agent, s);
    } else {
        println!("  let {agent} use the network and local ports in this conversation? y/n");
    }
}

fn pin_walled(agent: &str, s: &mut Screen) {
    s.pin(
        format!("let {agent} use the network and local ports in this conversation?"),
        vec![
            ("y", "yes, from its next turn".into()),
            ("n", "no, and don't ask again here".into()),
        ],
    );
}

fn answer_walled(e: &Engine, agent: &str, yes: bool) -> Result<()> {
    if yes {
        e.allow(rma_collab::adapter::NETWORK)?;
        println!(
            "{} {agent} may use the network and local ports from its next turn (/allow network)",
            ui::ok_mark()
        );
    } else {
        e.keep_walled()?;
        println!(
            "{} {agent} stays off the network; /allow network if you change your mind",
            ui::fail_mark()
        );
    }
    Ok(())
}

fn unpin(screen: &mut Option<Screen>) {
    if let Some(s) = screen {
        s.unpin();
    }
}

fn print_ask(a: &Ask, screen: &mut Option<Screen>) {
    let what = if a.tool == "Bash" { "run" } else { "use" };
    println!(
        "\n{} {} asks to {what}:",
        ui::yellow("?"),
        ui::bold(&a.agent),
    );
    // All of it: the end of a long command matters as much as its beginning.
    let text = printable(&a.text());
    for l in text.lines() {
        println!("  {l}");
    }
    let Some(s) = screen else {
        return;
    };
    // What to answer stays in sight; the command is above in full.
    let first = text.lines().next().unwrap_or("");
    let more = if text.lines().count() > 1 { " …" } else { "" };
    let mut answers = vec![("y", "yes, once".to_string())];
    let names: Vec<_> = a
        .rules()
        .iter()
        .map(|r| {
            r.trim_start_matches("Bash(")
                .trim_end_matches(" *)")
                .to_string()
        })
        .collect();
    if !names.is_empty() {
        answers.push((
            "a",
            format!(
                "always in this conversation: {}",
                printable(&names.join(", "))
            ),
        ));
    }
    answers.push(("all", "everything it asks, until you leave".into()));
    answers.push(("n", "no".into()));
    s.pin(
        format!("{} asks to {what}: {first}{more}", a.agent),
        answers,
    );
}

/// The path as the user would write it.
fn short(p: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home.as_deref().and_then(|h| p.strip_prefix(h).ok()) {
        Some(r) if r.as_os_str().is_empty() => "~".into(),
        Some(r) => format!("~/{}", r.display()),
        None => p.display().to_string(),
    }
}

/// Who runs which model and how hard it thinks, and how to change it.
fn print_models(e: &Engine, only: Option<&str>) -> Result<()> {
    let all = e.models()?;
    let wide = all.iter().map(|(a, ..)| a.len()).max().unwrap_or(0);
    for (a, c, from) in all.iter().filter(|(a, ..)| only.is_none_or(|o| o == a)) {
        println!(
            "  {} {}  {}",
            tint(a, &format!("● {a:<wide$}")),
            printable(&c.label()),
            ui::dim(&format!("({from})"))
        );
    }
    if only.is_none() {
        println!(
            "{}",
            ui::dim(&format!(
                "  /model <agent> <name> and /effort <agent> <level> change it here; for good, \
                 model = \"…\" and effort = \"…\" under [collaboration.agents.<agent>] in {}",
                paths::config_file().display()
            ))
        );
    }
    Ok(())
}

/// What the user must know before writing: who takes part, what they may do and who
/// receives it.
fn header(e: &Engine, title: &str) -> Result<()> {
    let meta = e.store.meta()?;
    let known = e.config().resolved_agents()?;
    let edge = ui::dim("│");
    println!("{} {}", ui::dim("╭"), ui::bold_cyan(title));
    if let Some(p) = &meta.project {
        println!("{edge} {}", printable(&short(p)));
    }
    let wide = meta.agents.iter().map(|a| a.len()).max().unwrap_or(0);
    let models = e.models()?;
    for (a, to) in e.disclosure()? {
        let who = to.split([',', '(']).next().unwrap_or(&to).trim();
        let may = match known.get(&a).map(|c| c.access) {
            Some(AgentAccess::Full) => "reads, edits and runs commands here",
            Some(AgentAccess::Read) => "reads files here",
            _ => "text only",
        };
        let model = models
            .iter()
            .find(|(x, ..)| *x == a)
            .map_or(String::new(), |(_, c, _)| c.label());
        println!(
            "{edge} {} {} {}",
            tint(&a, &format!("● {a:<wide$}")),
            ui::bold(&printable(&model)),
            ui::dim(&format!("· {} · {may}", printable(who)))
        );
    }
    if e.config().privacy.anonymize {
        println!(
            "{edge} {}",
            ui::dim("Personal data in messages is replaced; files they read are not.")
        );
    }
    println!(
        "{} {}",
        ui::dim("╰"),
        ui::dim("Messages and what they read go to these providers, on your accounts. /model changes models.")
    );
    Ok(())
}

/// The work begun by one message.
#[derive(Default)]
struct Work {
    since: Option<Instant>,
    tokens: u64,
    files: std::collections::BTreeMap<String, Option<std::time::SystemTime>>,
}

impl Work {
    fn begin(e: &Engine) -> Result<Work> {
        let project = e.store.meta()?.project;
        Ok(Work {
            since: Some(Instant::now()),
            tokens: e.store.total_usage()?.total(),
            files: project.map_or_else(Default::default, |p| engine::dirty_files(&p)),
        })
    }

    /// How long it took and what it left behind.
    fn end(&mut self, e: &Engine, notify: Notify) -> Result<()> {
        let was = std::mem::take(self);
        let (Some(since), meta) = (was.since, e.store.meta()?) else {
            return Ok(());
        };
        let spent = since.elapsed();
        if meta.run.is_some_and(|r| r.status != RunStatus::Done) || spent < Duration::from_secs(5) {
            return Ok(());
        }
        let now = meta
            .project
            .map_or_else(Default::default, |p| engine::dirty_files(&p));
        let n = now
            .iter()
            .filter(|(f, t)| was.files.get(*f) != Some(*t))
            .count()
            + was.files.keys().filter(|f| !now.contains_key(*f)).count();
        let mut line = format!("done in {}", took(spent));
        if n > 0 {
            line.push_str(&format!(
                " · {n} file{} changed (/diff)",
                if n == 1 { "" } else { "s" }
            ));
        }
        let used = e.store.total_usage()?.total().saturating_sub(was.tokens);
        line.push_str(&format!(" · {} tokens", ui::human(used)));
        println!("\n{} {}", ui::ok_mark(), ui::dim(&line));
        // For someone who went to do something else.
        if spent > Duration::from_secs(30) {
            extra::call(notify, "the agents are done");
        }
        Ok(())
    }
}

fn diff(e: &Engine, file: Option<&str>) -> Result<()> {
    let dir = e.store.meta()?.project.context("no project")?;
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("--no-pager")
            .args(args)
            .current_dir(&dir)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
    };
    if !git(&["rev-parse", "--git-dir"])?.status.success() {
        bail!("{} is not a git repository", short(&dir));
    }
    let new = git(&["ls-files", "-o", "--exclude-standard"])?.stdout;
    let new = String::from_utf8_lossy(&new).into_owned();
    // Without a commit yet there is no HEAD to compare with.
    let base = if git(&["rev-parse", "--verify", "HEAD"])?.status.success() {
        "HEAD"
    } else {
        "--cached"
    };
    let mut args = vec!["diff", "--no-ext-diff", "--no-color", base];
    match file {
        None => args.push("--stat"),
        Some(f) => {
            let f = f.trim_start_matches('@');
            if new.lines().any(|n| n == f) {
                let text = std::fs::read(dir.join(f))?;
                println!("{}", ui::bold(&format!("{} (new)", printable(f))));
                for l in printable(&String::from_utf8_lossy(&text)).lines() {
                    println!("{}", ui::green(&format!("+{l}")));
                }
                return Ok(());
            }
            args.extend(["--", f]);
        }
    }
    let out = git(&args)?.stdout;
    let out = printable(&String::from_utf8_lossy(&out));
    let whole = file.is_some();
    for l in out.lines() {
        println!(
            "{}",
            match l.as_bytes().first() {
                Some(b'+') if whole => ui::green(l),
                Some(b'-') if whole => ui::red(l),
                Some(b'@') if whole => ui::cyan(l),
                _ => l.into(),
            }
        );
    }
    if !whole {
        for f in new.lines() {
            println!(" {} {}", printable(f), ui::green("new"));
        }
    }
    if out.is_empty() && (whole || new.is_empty()) {
        println!("nothing changed since the last commit");
    }
    Ok(())
}

/// `rma one` shows one voice: how the work goes behind it stays out of the way.
#[derive(Default)]
struct Quiet {
    /// The board shown last: tasks through, tasks, and which plan.
    board: Option<(usize, usize, String)>,
    /// Agents at work whose words the user may see as they are written.
    aloud: BTreeSet<String>,
}

impl Quiet {
    /// `aloud`: `rma one` shows what this turn says, so it may be read as it is written.
    fn begins(&mut self, e: &Engine, agent: &str, aloud: bool) {
        let one = (e.store.meta()).is_ok_and(|m| m.run.is_some_and(|r| r.one && !r.room));
        if aloud || !one {
            self.aloud.insert(agent.into());
        } else {
            self.aloud.remove(agent);
        }
    }

    fn aloud(&self, agent: &str) -> bool {
        self.aloud.contains(agent)
    }

    fn hides(&mut self, e: &Engine, ev: &Event) -> bool {
        // A room is everyone's voice: nothing is kept out of sight.
        let one = e
            .store
            .meta()
            .is_ok_and(|m| m.run.is_some_and(|r| r.one && !r.room));
        if !one {
            return false;
        }
        match ev {
            // What each one proposes stays in sight, in short.
            // An agent called by name speaks for itself.
            Event::Message(m) => {
                m.sender != USER && m.sender != FUSION && m.kind != Kind::Draft && m.run != 0
            }
            Event::Round { .. } | Event::Step { .. } | Event::Started { .. } => true,
            Event::Finished { .. } => true,
            // Without the panel: the board when it is made and when a task is through.
            Event::Board(t) => {
                let n = t.iter().filter(|x| !x.open).count();
                let id = t.first().map_or(String::new(), |x| x.id.clone());
                let new = Some((n, t.len(), id));
                std::mem::replace(&mut self.board, new.clone()) == new
            }
            Event::Notice(n) => {
                n.starts_with("goal reached")
                    || n.contains(" changed: ")
                    || n.starts_with("changed while")
            }
            _ => false,
        }
    }
}

/// The board in the panel, with the tasks being worked on marked; nothing without tasks.
fn refresh_tasks(s: &mut Screen) {
    s.tasks = if s.board.is_empty() {
        vec![]
    } else {
        board(&s.board, &s.working_ids())
            .lines()
            .map(String::from)
            .collect()
    };
}

/// A step, or the words of an agent: in the panel, and every step in the log with Ctrl+O.
fn on_activity(
    screen: &mut Option<Screen>,
    agent: &str,
    what: &Activity,
    hidden: bool,
) -> Option<String> {
    let Some(s) = screen else {
        return event_line(&Event::Activity {
            agent: agent.into(),
            what: what.clone(),
        });
    };
    let (mark, text) = s.activity(agent, what, !hidden || s.details)?;
    if !s.details {
        return None;
    }
    let mark = match mark {
        Mark::Failed => ui::red("✗"),
        _ => tint(agent, "✓"),
    };
    let room = ui::width().saturating_sub(6);
    let mut cut: String = text.chars().take(room).collect();
    if cut.len() < text.len() {
        cut.push('…');
    }
    Some(format!("  {mark} {}", ui::dim(&cut)))
}

/// What the user wrote, in the conversation.
fn print_typed(t: &str) {
    for l in printable(t).lines() {
        println!("{} {l}", ui::green("┃"));
    }
}

/// A message that waits, as the user would type it.
fn as_typed(q: &Queued) -> String {
    match &q.to {
        // "codex, look at this" already names it.
        Some(a)
            if !q
                .text
                .to_lowercase()
                .trim_start_matches('@')
                .starts_with(&a.to_lowercase()) =>
        {
            format!("/{a} {}", q.text)
        }
        _ => q.text.clone(),
    }
}

fn shown_queue(q: &[Queued]) -> Vec<String> {
    q.iter().map(|q| printable(&as_typed(q))).collect()
}

/// `/focus`: of a request, what was done in a line and the answer.
#[derive(Default)]
struct Focus {
    on: bool,
    did: Vec<String>,
    /// The last message of each.
    said: Vec<Message>,
}

impl Focus {
    fn keep(&mut self, m: Message) {
        self.said.retain(|x| x.sender != m.sender);
        self.said.push(m);
    }

    fn did(&mut self, agent: &str, did: &str) {
        if self.on && !did.is_empty() {
            self.did.push(format!("{agent}: {did}"));
        }
    }

    fn show(&mut self) {
        let did = std::mem::take(&mut self.did);
        if !did.is_empty() {
            println!("\n{}", ui::dim(&did.join(" · ")));
        }
        let said = std::mem::take(&mut self.said);
        let one = said.iter().any(|m| m.sender == FUSION);
        for m in said.iter().filter(|m| !one || m.sender == FUSION) {
            print_message(m);
        }
    }

    /// The last request and its answer, when the view is turned on.
    fn last(&self, e: &Engine) -> Result<()> {
        let ms = e.store.messages()?;
        let asked = |m: &Message| m.sender == USER && m.kind == Kind::UserMessage;
        let Some(i) = ms.iter().rposition(asked) else {
            return Ok(());
        };
        print_typed(&ms[i].content);
        let mut f = Focus::default();
        for m in ms[i + 1..].iter().filter(|m| m.sender != USER) {
            if !matches!(m.kind, Kind::Draft | Kind::ContextUpdate | Kind::Error) {
                f.keep(m.clone());
            }
        }
        f.show();
        Ok(())
    }
}

/// With the box: a finished turn in one line, the steps of a running one in the panel.
fn on_screen(screen: &mut Option<Screen>, ev: &Event, focus: &mut Focus) -> Option<String> {
    let Some(s) = screen else {
        return event_line(ev);
    };
    match ev {
        Event::Started { agent, .. } => s.started(agent),
        // In the panel while they work; once more when they are done.
        Event::Board(t) => {
            s.board = t.clone();
            refresh_tasks(s);
        }
        Event::Step {
            agent, what, ids, ..
        } => {
            s.step(agent, what, ids);
            refresh_tasks(s);
            return event_line(ev);
        }
        Event::Finished { agent, usage, secs } => {
            let did = s.finished(agent);
            refresh_tasks(s);
            focus.did(agent, &did);
            let did = if did.is_empty() {
                did
            } else {
                format!(" · {did}")
            };
            // A rule, as Codex closes a turn: "─ Worked for 1m02s ─".
            let text = format!(
                "─ {agent} worked for {}{did} · {} tokens in, {} out ",
                took(Duration::from_secs(*secs)),
                ui::human(usage.input),
                ui::human(usage.output)
            );
            let rest = ui::width().saturating_sub(text.chars().count() + 1);
            return Some(ui::dim(&format!("{text}{}", "─".repeat(rest))));
        }
        Event::Failed { agent, .. } => {
            s.finished(agent);
            refresh_tasks(s);
            return event_line(ev);
        }
        ev => return event_line(ev),
    }
    None
}

/// Show where to write: the box, or `> ` in a terminal without it. `now`: what changed is
/// drawn at once, not with what else comes in the next moment.
fn prompt(
    e: &Engine,
    screen: &mut Option<Screen>,
    busy: bool,
    foot: &mut Foot,
    now: bool,
) -> Result<()> {
    if let Some(s) = screen {
        if foot.stale || s.busy != busy {
            s.status = foot.line(e, busy, &s.context)?;
            foot.stale = false;
        }
        s.busy = busy;
        return s.changed(now);
    }
    if std::io::stdin().is_terminal() {
        println!("{}", ui::dim(&status(e)?));
        print!("> ");
    }
    Ok(())
}

/// The line under the box: what it says and whether that changed since it was last read
/// from disk.
struct Foot {
    items: Vec<String>,
    stale: bool,
}

/// What the line under the box can say, and what it says unless told otherwise.
const ITEMS: [&str; 6] = [
    "state",
    "mode",
    "tokens",
    "models",
    "context",
    "conversation",
];
const USUAL: [&str; 3] = ["state", "mode", "tokens"];

impl Foot {
    /// `/statusline`.
    fn choose(&mut self, items: Vec<String>) -> Result<()> {
        if let Some(x) = items.iter().find(|i| !ITEMS.contains(&i.as_str())) {
            bail!("no item {x:?}: {}", ITEMS.join(", "));
        }
        if items.is_empty() {
            let now = if self.items.is_empty() {
                USUAL.join(" ")
            } else {
                self.items.join(" ")
            };
            println!(
                "under the box: {now}\n  /statusline <items> changes it here ({});",
                ITEMS.join(", ")
            );
            println!(
                "  for good: status_line = [\"state\", …] under [collaboration.screen] in {}",
                paths::config_file().display()
            );
            return Ok(());
        }
        (self.items, self.stale) = (items, true);
        Ok(())
    }

    /// The state in a few words, the most telling first: a narrow terminal cuts the end.
    fn line(
        &self,
        e: &Engine,
        busy: bool,
        context: &std::collections::BTreeMap<String, (u64, Option<u64>)>,
    ) -> Result<String> {
        let usual = USUAL.map(String::from);
        let items = if self.items.is_empty() {
            &usual[..]
        } else {
            &self.items[..]
        };
        let m = e.store.meta()?;
        let mut parts: Vec<String> = vec![];
        for i in items {
            match i.as_str() {
                "state" => parts.extend(state(e, &m, busy)?),
                "mode"
                    if !matches!(
                        m.mode,
                        CollabMode::Fusion | CollabMode::Collaborative | CollabMode::Room
                    ) =>
                {
                    parts.push(format!("{} mode", mode_name(m.mode)))
                }
                "tokens" => {
                    let used = e.store.total_usage()?.total();
                    if used > 0 {
                        parts.push(format!("{} tokens", ui::human(used)));
                    }
                }
                "models" => {
                    for (a, c, _) in e.models()? {
                        parts.push(format!("{a} {}", printable(&c.label())));
                    }
                }
                "context" => parts.extend(
                    context
                        .iter()
                        .map(|(a, c)| format!("{a} {}", extra::context(c))),
                ),
                "conversation" => parts.push(m.id.clone()),
                _ => {}
            }
        }
        Ok(parts.join(" · "))
    }
}

fn state(e: &Engine, m: &store::Meta, busy: bool) -> Result<Vec<String>> {
    let mut parts = vec![];
    if let Some(r) = m
        .run
        .as_ref()
        .filter(|r| busy || r.status != RunStatus::Done)
    {
        if r.mode == CollabMode::Team {
            let b = e.board()?;
            if b.is_empty() {
                parts.push("planning".into());
            } else {
                let done = b.iter().filter(|t| !t.open).count();
                parts.push(format!("{done}/{} tasks done", b.len()));
            }
        } else if r.mode == CollabMode::Fusion && r.room {
            parts.push(
                match r.round {
                    1 => "everyone answers",
                    3 => "talking it over",
                    _ => "settling the plan",
                }
                .into(),
            );
        } else if r.mode == CollabMode::Fusion {
            parts.push(
                match r.round {
                    1 => "thinking, each on its own",
                    3 => "arguing a disagreement out",
                    _ => "putting it together",
                }
                .into(),
            );
        } else {
            parts.push(format!("round {}/{}", r.round, r.max_rounds));
        }
        if !busy {
            parts.push("/resume goes on".into());
        }
    }
    Ok(parts)
}

fn status(e: &Engine) -> Result<String> {
    let m = e.store.meta()?;
    let mut s = format!("── {}", mode_name(m.mode));
    if let Some(r) = &m.run {
        s.push_str(&format!(
            " · {} {} {}/{} {:?}",
            mode_name(r.mode),
            if r.mode == CollabMode::Team {
                "turn"
            } else {
                "round"
            },
            r.round,
            r.max_rounds,
            r.status
        ));
    }
    for a in &m.agents {
        s.push_str(&format!(
            " · {a} {}",
            ui::human(e.store.agent(a)?.usage.total())
        ));
    }
    Ok(s + " tokens ──")
}

// ---------------------------------------------------------------- commands without agents

fn local(e: &Engine, c: Command) -> Result<()> {
    let s = &e.store;
    match c {
        Command::Pause => {
            e.control.pause.store(true, Ordering::SeqCst);
            println!("pausing when the agents finish this turn");
        }
        Command::Stop => {
            e.control.cancel.store(true, Ordering::SeqCst);
            println!("stopping");
        }
        Command::Mode(None) => println!("{}", mode_name(s.meta()?.mode)),
        Command::Mode(Some(m)) => {
            s.update_meta(|x| x.mode = m)?;
            println!("mode: {}", mode_name(m));
        }
        Command::Agents => {
            for (a, to) in e.disclosure()? {
                let st = s.agent(&a)?;
                println!(
                    "{}: {to}\n  {} turns, {} tokens in ({} cached), {} out",
                    ui::bold(&a),
                    st.turns,
                    ui::human(st.usage.input),
                    ui::human(st.usage.cached),
                    ui::human(st.usage.output)
                );
            }
        }
        Command::Context => show_markdown(&s.context()?.markdown()),
        Command::Allow(rule) => {
            let rules = match rule {
                Some(r) => e.allow(&r)?,
                None => s.meta()?.allow,
            };
            println!(
                "Claude Code may also use, in this conversation: {}",
                if rules.is_empty() {
                    "nothing yet".into()
                } else {
                    printable(&rules.join(", "))
                }
            );
        }
        Command::Model { agent, name } => {
            if let (Some(a), Some(n)) = (&agent, &name) {
                e.choose(a, Some(n), None)?;
            }
            print_models(e, agent.as_deref())?;
        }
        Command::Effort { agent, level } => {
            e.choose(&agent, None, Some(&level))?;
            print_models(e, Some(&agent))?;
        }
        Command::Diff(f) => diff(e, f.as_deref())?,
        Command::Tasks => match e.board()? {
            b if b.is_empty() => println!("no tasks: /team <goal> gives the agents one"),
            b => println!("{}", board(&b, &[])),
        },
        Command::History(f) => {
            for m in f.apply(&s.messages()?) {
                print_message(m);
            }
        }
        Command::Show(id) => {
            let m = s.message(&id)?;
            show_markdown(&store::markdown_message(&m));
        }
        Command::Consensus => {
            let c = s.context()?;
            entries(&c, Topic::Agreement);
            entries(&c, Topic::Decision);
            println!(
                "{}",
                ui::dim(&format!(
                    "{} disagreements open",
                    c.open(Topic::Disagreement).count()
                ))
            );
        }
        Command::Disagreements => entries(&s.context()?, Topic::Disagreement),
        Command::Pending => entries(&s.context()?, Topic::Question),
        Command::Checkpoint(n) => println!(
            "checkpoint {0} saved: rma chat restore {1} {0}",
            s.checkpoint(n.as_deref())?,
            s.id()
        ),
        Command::Fact(t) => noted(&e.note(Topic::Fact, &t)?),
        Command::Hypothesis(t) => noted(&e.note(Topic::Hypothesis, &t)?),
        Command::Decide(t) => noted(&e.note(Topic::Decision, &t)?),
        Command::Accept(id) => noted(&e.accept(&id)?),
        Command::Close { id, note } => noted(&e.close(&id, note)?),
        Command::Attach(p) => {
            let m = e.attach(Path::new(&p))?;
            let to: Vec<_> = e.disclosure()?.into_iter().map(|(_, to)| to).collect();
            println!("{} attached; next turn it goes to: {}", m.id, to.join("; "));
        }
        Command::Prompt(a) => {
            println!(
                "{}",
                printable(&engine::export_prompt(s, e.config(), &a, Task::Build)?)
            )
        }
        Command::Import { agent, file } => {
            import(s, e.config(), &agent, Path::new(&file), None, None, None)?
        }
        Command::Export(None) => println!("{}", printable(&s.export_markdown()?)),
        Command::Export(Some(f)) => {
            let text = if f.ends_with(".json") {
                s.export_json()?
            } else {
                s.export_markdown()?
            };
            write_new(Path::new(&f), &text)?;
        }
        Command::Status => println!("{}", extra::status(e, None)?),
        Command::Copy(id) => println!("{}", extra::copy(e, id.as_deref())?),
        Command::Transcript => println!("{}", extra::transcript(e)?),
        Command::Focus | Command::StatusLine(_) => bail!("only in `rma chat` and `rma one`"),
        Command::Help => println!("{}", command::HELP),
        c => bail!("{c:?}"),
    }
    Ok(())
}

fn noted(c: &Shared) {
    println!("shared context is now version {}", c.version);
}

fn entries(c: &Shared, t: Topic) {
    println!("{}", ui::bold(t.heading()));
    let mut n = 0;
    for e in c.open(t) {
        println!("  {}", printable(&e.line()));
        n += 1;
    }
    if n == 0 {
        println!("  {}", ui::dim("none"));
    }
}

fn write_new(p: &Path, text: &str) -> Result<()> {
    write_private(p, text)?;
    eprintln!("wrote {}", p.display());
    Ok(())
}

/// A file that is not there yet, for the user alone.
fn write_private(p: &Path, text: &str) -> Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(p)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .with_context(|| p.display().to_string())?;
    Ok(())
}

fn import(
    s: &Store,
    cfg: &CollaborationConfig,
    agent: &str,
    file: &Path,
    kind: Option<Kind>,
    reply_to: Option<String>,
    origin: Option<String>,
) -> Result<()> {
    const LIMIT: u64 = 1024 * 1024;
    let reader: Box<dyn Read> = if file == Path::new("-") {
        Box::new(std::io::stdin())
    } else {
        Box::new(std::fs::File::open(file).with_context(|| file.display().to_string())?)
    };
    let mut text = String::new();
    reader.take(LIMIT + 1).read_to_string(&mut text)?;
    if text.len() as u64 > LIMIT {
        bail!("answer exceeds 1 MiB");
    }
    let origin = origin.or(Some("imported by the user".into()));
    match engine::import(s, &run_here(cfg)?, agent, &text, kind, reply_to, origin)? {
        Some(m) => println!(
            "{} from {agent} added; the agents see it on their next turn",
            m.id
        ),
        None => println!("already imported"),
    }
    Ok(())
}

// ---------------------------------------------------------------- output

fn name(who: &str) -> String {
    let up = who.to_uppercase();
    match who {
        USER => ui::bold_green(&up),
        "claude" => ui::yellow(&up),
        "codex" => ui::cyan(&up),
        _ => ui::magenta(&up),
    }
}

fn show_markdown(md: &str) {
    let md = printable(md);
    if !ui::enabled() {
        return print!("{md}");
    }
    for l in markdown::render(&md, ui::width()) {
        println!("{}", l.replacen(markdown::COPY, "    ", 1));
    }
}

/// The color of who speaks.
fn tint(who: &str, s: &str) -> String {
    match who {
        USER => ui::green(s),
        "claude" => ui::yellow(s),
        "codex" => ui::cyan(s),
        _ => ui::magenta(s),
    }
}

/// How a kind of note is shown: its mark and its text.
fn note_line(n: &Note) -> Option<(String, String)> {
    let id = |i: &Option<String>| i.clone().unwrap_or_default();
    let (mark, text) = match n {
        Note::Entry {
            topic,
            text,
            about,
            to,
        } => {
            let mark = match topic {
                Topic::Agreement => ui::green("+ "),
                Topic::Disagreement => ui::red("- "),
                Topic::Question => ui::yellow("? "),
                _ => ui::dim("· "),
            };
            let mut head = topic.as_str().to_string();
            if let Some(a) = about {
                head.push_str(&format!(" {a}"));
            }
            if let Some(t) = to {
                head.push_str(&format!(" @{t}"));
            }
            (mark, format!("*{head}:* {text}"))
        }
        Note::Task { to, text } => {
            let to = to.as_ref().map_or(String::new(), |t| format!("**@{t}** "));
            (ui::dim("☐ "), format!("{to}{text}"))
        }
        Note::Finished(i, t) => (ui::green("✔ "), format!("**{} finished** {t}", id(i))),
        Note::Approve(i, t) => (ui::green("✔ "), format!("**{} approved** {t}", id(i))),
        Note::Rework(i, t) => (ui::red("↺ "), format!("**{} sent back** {t}", id(i))),
        Note::Blocked(i, t) => (ui::red("■ "), format!("**{} blocked** {t}", id(i))),
        Note::Drop(i, t) => (ui::dim("✕ "), format!("**{} dropped** {t}", id(i))),
        Note::Achieved => (ui::green("★ "), "**goal reached**".into()),
        // Bookkeeping between the agents and rma.
        Note::Answers(_) | Note::Need(_) | Note::Done => return None,
    };
    Some((mark, printable(&text)))
}

/// The task board, one line per task; `working`: those an agent is on right now.
fn board(tasks: &[Entry], working: &[String]) -> String {
    let done = tasks.iter().filter(|e| !e.open).count();
    let mut out = format!(
        "{} {}",
        ui::bold(&format!("Tasks {done}/{}", tasks.len())),
        ui::bar(done as f64 / tasks.len().max(1) as f64, 20)
    );
    for e in tasks {
        let who = e.to.as_deref().unwrap_or("?");
        let dropped = e.note.as_deref().is_some_and(|n| n.starts_with("dropped"));
        let (mark, state) = match e.state {
            _ if !e.open && dropped => (ui::dim("✕"), "dropped"),
            _ if !e.open => (ui::green("✔"), ""),
            _ if working.contains(&e.id) => (
                ui::bold_cyan("▶"),
                if e.state == Some(TaskState::Review) {
                    "being reviewed"
                } else {
                    "in progress"
                },
            ),
            Some(TaskState::Review) => (ui::yellow("◐"), "in review"),
            Some(TaskState::Rework) => (ui::red("↺"), "sent back"),
            Some(TaskState::Blocked) => (ui::red("■"), "blocked"),
            _ => (ui::dim("☐"), ""),
        };
        let room = ui::width().saturating_sub(24 + who.len() + state.len());
        let one = printable(&e.text)
            .replace('\n', " ")
            .replace("[parallel] ", "");
        let mut text: String = one.chars().take(room).collect();
        if text.len() < one.len() {
            text.push('…');
        }
        let text = if e.open { text } else { ui::dim(&text) };
        out.push_str(&format!(
            "\n  {mark} {} {} {text} {}",
            ui::dim(&format!("{:<4}", e.id)),
            tint(who, who),
            ui::dim(state)
        ));
    }
    out
}

/// In a terminal: a colored edge in the speaker's color, Markdown rendered inside.
fn print_card(m: &Message) {
    let edge = tint(&m.sender, "┃");
    let mut info = vec![];
    if m.recipients.len() == 1 && m.recipients[0] != USER {
        info.push(format!("to {}", m.recipients[0]));
    }
    if let Some(model) = &m.model {
        info.push(printable(model));
    }
    match m.kind {
        Kind::AgentResponse | Kind::UserMessage => {}
        Kind::Hypothesis => info.push("ideas".into()),
        k => info.push(k.as_str().replace('_', " ")),
    }
    info.push(m.id.clone());
    if let Some(o) = &m.origin {
        info.push(printable(o));
    }
    println!(
        "\n{edge} {}  {}",
        if m.sender == FUSION {
            ui::bold("RMA")
        } else {
            name(&m.sender)
        },
        ui::dim(&info.join(" · "))
    );
    let (prose, notes) = parse_reply(&m.content);
    for l in markdown::render(&printable(&prose), ui::width() - 2) {
        if l.contains(markdown::COPY) {
            println!("{}", l.replacen(markdown::COPY, "    ", 1));
        } else {
            println!("{edge} {l}");
        }
    }
    let notes: Vec<_> = notes.iter().filter_map(note_line).collect();
    if m.sender != USER && !notes.is_empty() {
        println!("{edge}");
        for (mark, text) in notes {
            for (i, l) in markdown::render(&text, ui::width() - 4).iter().enumerate() {
                let l = l.replacen(markdown::COPY, "", 1);
                println!("{edge} {}{l}", if i == 0 { &mark } else { "  " });
            }
        }
    }
}

/// As the conversation goes. Of what lies behind a fused answer, what each agent proposed
/// and what it answered the other, in short: the whole waits in /history.
fn print_live(m: &Message) {
    let (prose, notes) = parse_reply(&m.content);
    let empty = prose.trim().is_empty() && notes.iter().all(|n| note_line(n).is_none());
    if empty {
        return;
    }
    if m.kind != Kind::Draft {
        return print_message(m);
    }
    // One voice thinking: each agent's part in its color, under RMA.
    let what = match m.round {
        engine::FUSION_DRAFTS => "thinks",
        engine::FUSION_REPLIES => "answers the other",
        _ => return,
    };
    if !ui::enabled() {
        return;
    }
    let edge = ui::dim("┆");
    println!(
        "\n{edge} {}  {} {}",
        ui::bold("RMA"),
        tint(&m.sender, &format!("● {}", m.sender)),
        ui::dim(&format!("{what} · {}", m.id))
    );
    let lines = markdown::render(&printable(&prose), ui::width() - 4);
    for l in lines.iter().take(IDEA_LINES) {
        println!("{edge}   {}", ui::dim(&l.replacen(markdown::COPY, "", 1)));
    }
    if lines.len() > IDEA_LINES {
        println!(
            "{edge}   {}",
            ui::dim(&format!("… /show {} for all of it", m.id))
        );
    }
}

/// Lines of a proposal shown as it comes.
const IDEA_LINES: usize = 8;

fn print_message(m: &Message) {
    if ui::enabled() {
        return print_card(m);
    }
    let to = match m.recipients.len() {
        0 => String::new(),
        1 => format!(" → {}", m.recipients[0]),
        _ => format!(" → {}", m.recipients.join(", ")),
    };
    let mut info = format!("{} · {}", m.id, m.kind);
    if m.round > 0 {
        info.push_str(&format!(" · round {}", m.round));
    }
    if let Some(r) = &m.reply_to {
        info.push_str(&format!(" · re {r}"));
    }
    if let Some(o) = &m.origin {
        info.push_str(&format!(" · {}", printable(o)));
    }
    println!("\n{}{to}  {}", name(&m.sender), ui::dim(&info));
    println!("{}", printable(&parse_reply(&m.content).0));
    if let Some(i) = notes_start(&m.content).filter(|_| m.sender != USER) {
        for l in m.content[i..]
            .lines()
            .filter(|l| !l.contains("notes>") && !l.trim().is_empty())
        {
            println!("{}", ui::dim(&format!("  · {}", printable(l.trim()))));
        }
    }
}

fn heading(s: &str) -> String {
    if !ui::enabled() {
        return format!("\n{s}");
    }
    let rest = ui::width().saturating_sub(s.chars().count() + 4);
    format!(
        "\n{} {} {}",
        ui::dim("──"),
        ui::bold(s),
        ui::dim(&"─".repeat(rest))
    )
}

fn event_line(e: &Event) -> Option<String> {
    Some(match e {
        Event::Message(_) => return None,
        Event::Round { round, max } => heading(&format!("Round {round}/{max}")),
        Event::Step {
            turn,
            max,
            agent,
            what,
            ..
        } => heading(&format!("Turn {turn}/{max} · {agent} {what}")),
        Event::Activity { agent, what } => {
            let text = match what {
                Activity::ToolStarted {
                    parent: None,
                    tool,
                    target,
                    ..
                } => say(tool, target, true),
                Activity::Thinking { summary: Some(t) } => {
                    format!("Thought: {}", printable(t).replace('\n', " "))
                }
                _ => return None,
            };
            let room = ui::width().saturating_sub(4);
            let text: String = text.chars().take(room).collect();
            format!("{} {}", tint(agent, "  •"), ui::dim(&text))
        }
        // Shown over the box only.
        Event::Queue(_) => return None,
        Event::Board(tasks) if tasks.is_empty() => return None,
        Event::Board(tasks) => format!("\n{}", board(tasks, &[])),
        Event::Started { agent, .. } => ui::dim(&format!("{agent} is thinking…")),
        Event::Finished { agent, usage, secs } => ui::dim(&format!(
            "{agent} answered in {secs} s ({} tokens in, {} out)",
            ui::human(usage.input),
            ui::human(usage.output)
        )),
        Event::Failed { agent, error } => {
            format!("{} {agent}: {}", ui::fail_mark(), printable(error))
        }
        Event::PromptReady { agent, path } => format!(
            "{} for {agent}: paste {} there, then /import {agent} <file>",
            ui::bold("prompt ready"),
            path.display()
        ),
        Event::Ask(a) => format!("{} asks to use {}", a.agent, printable(&a.text())),
        Event::Walled { agent, command } => format!(
            "{} {agent}'s sandbox kept `{}` from the network and local ports: /allow network lets it",
            ui::warn_mark(),
            printable(command)
        ),
        Event::Notice(n) => ui::dim(n),
    })
}
