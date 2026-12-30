//! `rma chat`: the terminal side of [`rma_collab`] (docs/COLLABORATION.md).

pub mod mcp;
mod screen;

use crate::chat::screen::{Act, Screen};
use crate::{markdown, ui};
use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use rma_collab::ask::Ask;
use rma_collab::bridge::Bridge;
use rma_collab::command::{self, mode_name, Command, Filter};
use rma_collab::context::{
    notes_start, parse_reply, Context as Shared, Entry, Note, TaskState, Topic,
};
use rma_collab::engine::{self, Engine, Event};
use rma_collab::message::{Kind, Message, FUSION, USER};
use rma_collab::privacy::printable;
use rma_collab::prompt::Task;
use rma_collab::store::{self, RunStatus, Store};
use rma_core::config::{AdapterKind, AgentAccess, CollabMode, CollaborationConfig};
use rma_core::{paths, Config};
use std::collections::VecDeque;
use std::io::{BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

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
    one_shot(s, cfg, text, false, &opts.allow, None)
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
    // Unlike the hooks: a broken config must not silently change what is sent where.
    let cfg = Config::load()?.collaboration;
    match action {
        None => {
            let (s, cfg) = match resume {
                Some(id) => reopen(id.as_deref(), cfg, &opts)?,
                None => start(cfg, &opts)?,
            };
            interactive(s, cfg, &opts.allow)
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
            In::Line(_) | In::Eof | In::Term(_) => {}
        }
    }
}

fn interactive(s: Store, cfg: CollaborationConfig, allow: &[String]) -> Result<i32> {
    let (tx, rx) = mpsc::channel();
    let e = engine_with(s, cfg, &tx)?;
    for r in allow {
        e.allow(r)?;
    }
    let tty = std::io::stdin().is_terminal();
    println!(
        "{} {}",
        ui::bold_cyan("rma chat"),
        ui::dim(&format!("{} · /help for commands", e.store.id()))
    );
    disclose(&e)?;
    if tty {
        println!(
            "{}",
            ui::dim(if e.store.meta()?.mode == CollabMode::Fusion {
                "Say what you want: questions get one answer, work gets done."
            } else {
                "Plain text: they talk it over. /team <goal>: they do the work. Or `rma one`: a single voice."
            })
        );
    }
    let old = e.store.messages()?;
    if !old.is_empty() {
        println!(
            "{}",
            ui::dim(&format!("{} messages so far; the last ones:", old.len()))
        );
        for m in old.iter().rev().take(3).rev() {
            print_message(m);
        }
    }
    let mut screen = Screen::open()?;
    let boxed = screen.is_some();
    e.control.asking.store(boxed, Ordering::SeqCst);
    let mut asks: VecDeque<Ask> = VecDeque::new();
    let mut quiet = Quiet::default();
    let input = tx.clone();
    std::thread::spawn(move || {
        if boxed {
            while let Ok(ev) = crossterm::event::read() {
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
    let mut busy = false;
    let mut stopping = false;
    let mut eof = false;
    let mut waiting: VecDeque<String> = VecDeque::new();
    prompt(&e, &mut screen, false)?;
    loop {
        // The clocks of the agents at work go on.
        let got = if busy && boxed {
            rx.recv_timeout(Duration::from_secs(1))
        } else {
            rx.recv().map_err(Into::into)
        };
        let got = match got {
            Ok(x) => x,
            Err(RecvTimeoutError::Timeout) => {
                prompt(&e, &mut screen, busy)?;
                continue;
            }
            Err(x) => return Err(x.into()),
        };
        if let Some(s) = &mut screen {
            s.hide()?;
        }
        match got {
            In::Event(Event::Message(m)) => {
                if !quiet.hides(&e, &Event::Message(m.clone())) {
                    print_live(&m);
                }
            }
            In::Event(Event::Ask(a)) => {
                if asks.is_empty() {
                    print_ask(&a);
                }
                asks.push_back(*a);
            }
            In::Event(ev) => {
                if let Event::Finished { agent, .. } | Event::Failed { agent, .. } = &ev {
                    asks.retain(|a| &a.agent != agent);
                }
                let hidden = quiet.hides(&e, &ev);
                if let Some(l) = on_screen(&mut screen, &ev).filter(|_| !hidden) {
                    println!("{l}");
                }
            }
            In::Term(ev) => match screen.as_mut().and_then(|s| s.on(ev)) {
                Some(Act::Send(t)) => {
                    for (i, l) in t.lines().enumerate() {
                        let mark = if i == 0 { ">" } else { " " };
                        println!("{} {}", ui::bold_cyan(mark), printable(l));
                    }
                    match asks.front().and_then(|a| Reply::parse(&t, a)) {
                        Some(r) => {
                            if let Some(a) = asks.pop_front() {
                                reply(&e, &a, r)?;
                            }
                            // The answer may cover the others too.
                            while let Some(a) = asks.pop_front() {
                                if !e.permit(&a)? {
                                    print_ask(&a);
                                    asks.push_front(a);
                                    break;
                                }
                            }
                        }
                        None => waiting.push_back(t),
                    }
                }
                Some(Act::Interrupt) if busy && !stopping => {
                    stopping = true;
                    redirect = None;
                    local(&e, Command::Stop)?;
                }
                Some(Act::Interrupt | Act::Quit) => waiting.push_back("/quit".into()),
                Some(Act::Edited) | None => {}
            },
            In::Idle(r) => {
                (busy, stopping) = (false, false);
                asks.clear();
                if let Some(s) = &mut screen {
                    s.idle();
                }
                if let Err(x) = r {
                    println!("{} {x:#}", ui::fail_mark());
                }
                if let Some(command) = redirect.take() {
                    busy = true;
                    launch(&e, command, &tx);
                } else if !boxed {
                    prompt(&e, &mut screen, busy)?;
                }
            }
            In::Eof => eof = true,
            In::Line(l) => waiting.push_back(l),
        }
        // Someone typing acts at once; a script's lines run one after the other.
        while !waiting.is_empty() && (tty || !busy) {
            let l = waiting.pop_front().unwrap_or_default();
            if l.trim().is_empty() {
                continue;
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
                Command::Say(t) if busy => e.post_to_all(&t).map(|m| {
                    println!(
                        "{}",
                        ui::dim(&format!(
                            "{} noted: read when the next turn begins. Ctrl+C stops the current one",
                            m.id
                        ))
                    )
                }),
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
                    launch(&e, c, &tx);
                    Ok(())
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
                prompt(&e, &mut screen, busy)?;
            }
        }
        if boxed {
            prompt(&e, &mut screen, busy)?;
        }
        if eof && !busy && waiting.is_empty() {
            farewell(&e);
            return Ok(0);
        }
    }
}

fn farewell(e: &Engine) {
    println!(
        "{}",
        ui::dim(&format!(
            "continue with: rma chat --resume {}",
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
}

impl Reply {
    fn parse(t: &str, a: &Ask) -> Option<Reply> {
        Some(match t.trim().to_lowercase().as_str() {
            "y" | "yes" | "s" | "sim" => Reply::Yes,
            "a" | "always" | "sempre" if !a.rules().is_empty() => Reply::Always,
            "all" | "tudo" => Reply::Everything,
            "n" | "no" | "não" | "nao" => Reply::No,
            _ => return None,
        })
    }
}

fn reply(e: &Engine, a: &Ask, r: Reply) -> Result<()> {
    match r {
        Reply::No => println!("{} not allowed", ui::fail_mark()),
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
    a.answer(!matches!(r, Reply::No))
}

fn print_ask(a: &Ask) {
    println!(
        "\n{} {} wants to {}:\x07",
        ui::yellow("?"),
        ui::bold(&a.agent),
        if a.tool == "Bash" { "run" } else { "use" }
    );
    // All of it: the end of a long command matters as much as its beginning.
    for l in printable(&a.text()).lines() {
        println!("  {l}");
    }
    let rules = a.rules();
    let always = if rules.is_empty() {
        String::new()
    } else {
        format!("a = always {} · ", printable(&rules.join(" ")))
    };
    println!(
        "  {}",
        ui::dim(&format!(
            "type and Enter: y = yes · {always}all = everything, until you leave · n = no"
        ))
    );
}

/// `rma one` shows one voice: how the work goes behind it stays out of the way.
#[derive(Default)]
struct Quiet {
    done: Option<usize>,
}

impl Quiet {
    fn hides(&mut self, e: &Engine, ev: &Event) -> bool {
        let one = e.store.meta().is_ok_and(|m| m.run.is_some_and(|r| r.one));
        if !one {
            return false;
        }
        match ev {
            Event::Message(m) => m.sender != USER && m.sender != FUSION,
            Event::Round { .. } | Event::Step { .. } | Event::Started { .. } => true,
            Event::Finished { .. } => true,
            // The board when it is made and when a task is through.
            Event::Board(t) => {
                let n = t.iter().filter(|x| !x.open).count();
                self.done.replace(n) == Some(n) && n > 0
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

/// With the box: a finished turn in one line, the steps of a running one in the panel.
fn on_screen(screen: &mut Option<Screen>, ev: &Event) -> Option<String> {
    let Some(s) = screen else {
        return event_line(ev);
    };
    match ev {
        Event::Started { agent } => s.started(agent),
        Event::Activity { agent, text } => s.activity(agent, &printable(text).replace('\n', " ")),
        Event::Finished { agent, usage, secs } => {
            let did = s.finished(agent);
            let did = if did.is_empty() {
                did
            } else {
                format!(" · {did}")
            };
            return Some(ui::dim(&format!(
                "{agent} answered in {}{did} · {} tokens in, {} out",
                screen::took(Duration::from_secs(*secs)),
                ui::human(usage.input),
                ui::human(usage.output)
            )));
        }
        Event::Failed { agent, .. } => {
            s.finished(agent);
            return event_line(ev);
        }
        ev => return event_line(ev),
    }
    None
}

/// Show where to write: the box, or `> ` in a terminal without it.
fn prompt(e: &Engine, screen: &mut Option<Screen>, busy: bool) -> Result<()> {
    if let Some(s) = screen {
        s.busy = busy;
        s.status = status(e)?.trim_matches(['─', ' ']).into();
        return s.draw();
    }
    if std::io::stdin().is_terminal() {
        println!("{}", ui::dim(&status(e)?));
        print!("> ");
        std::io::stdout().flush()?;
    }
    Ok(())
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
        Command::Tasks => match e.board()? {
            b if b.is_empty() => println!("no tasks: /team <goal> gives the agents one"),
            b => println!("{}", board(&b)),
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
    eprintln!("wrote {}", p.display());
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

/// The task board, one line per task.
fn board(tasks: &[Entry]) -> String {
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
            Some(TaskState::Review) => (ui::yellow("◐"), "in review"),
            Some(TaskState::Rework) => (ui::red("↺"), "sent back"),
            Some(TaskState::Blocked) => (ui::red("■"), "blocked"),
            _ => (ui::dim("☐"), ""),
        };
        let room = ui::width().saturating_sub(24 + who.len() + state.len());
        let one = printable(&e.text).replace('\n', " ");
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
    if !matches!(m.kind, Kind::AgentResponse | Kind::UserMessage) {
        info.push(m.kind.as_str().replace('_', " "));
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

/// As the conversation goes: what lies behind a fused answer waits in /history.
fn print_live(m: &Message) {
    let (prose, notes) = parse_reply(&m.content);
    let empty = prose.trim().is_empty() && notes.iter().all(|n| note_line(n).is_none());
    if m.kind != Kind::Draft && !empty {
        print_message(m);
    }
}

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
        } => heading(&format!("Turn {turn}/{max} · {agent} {what}")),
        Event::Activity { agent, text } => {
            let text: String = printable(text)
                .chars()
                .take(ui::width().saturating_sub(4))
                .collect();
            format!("{} {}", tint(agent, "  ›"), ui::dim(&text))
        }
        Event::Board(tasks) if tasks.is_empty() => return None,
        Event::Board(tasks) => format!("\n{}", board(tasks)),
        Event::Started { agent } => ui::dim(&format!("{agent} is thinking…")),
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
        Event::Notice(n) => ui::dim(n),
    })
}
