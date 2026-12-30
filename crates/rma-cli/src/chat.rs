//! `rma chat`: the terminal side of [`rma_collab`] (docs/COLLABORATION.md).

use crate::ui;
use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use rma_collab::bridge::Bridge;
use rma_collab::command::{self, mode_name, Command, Filter};
use rma_collab::context::{parse_reply, Context as Shared, Topic, NOTES_OPEN};
use rma_collab::engine::{self, Engine, Event};
use rma_collab::message::{Kind, Message, USER};
use rma_collab::privacy::printable;
use rma_collab::prompt::Task;
use rma_collab::store::{self, Store};
use rma_core::config::{AdapterKind, AgentAccess, CollabMode, CollaborationConfig};
use rma_core::{paths, Config};
use std::collections::VecDeque;
use std::io::{BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;

#[derive(Args, Clone, Default)]
pub struct StartOpts {
    /// Optional title for a new conversation.
    #[arg(long)]
    title: Option<String>,
    /// Agents that take part (default: every enabled one that is installed).
    #[arg(long, value_delimiter = ',')]
    agents: Vec<String>,
    /// independent, collaborative, debate, directed or moderator.
    #[arg(long)]
    mode: Option<String>,
    /// Most rounds per discussion.
    #[arg(long)]
    rounds: Option<u32>,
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
            interactive(s, cfg)
        }
        Some(ChatAction::Send {
            session,
            json,
            opts,
            line,
        }) => {
            let (s, cfg) = match session {
                Some(id) => reopen(Some(&id), cfg, &opts)?,
                None => start(cfg, &opts)?,
            };
            one_shot(s, cfg, &line.join(" "), json)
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
            if mode == CollabMode::Directed {
                CollabMode::Debate
            } else {
                mode
            },
            &t,
            true,
        ),
        Command::Debate(t) => e.discuss(CollabMode::Debate, &t, false),
        Command::Direct { agent, text } => e.direct(&agent, None, false, &text),
        Command::Ask { agent, about, text } => e.direct(&agent, about.as_deref(), true, &text),
        Command::Reply { id, text } => e.reply(&id, &text),
        Command::Round => e.round(),
        Command::Resume => e.resume(),
        Command::Summary => e.summary(),
        c => bail!("{c:?} does not run agents"),
    }
}

fn one_shot(s: Store, cfg: CollaborationConfig, line: &str, json: bool) -> Result<i32> {
    let (tx, rx) = mpsc::channel();
    let e = engine_with(s, cfg, &tx)?;
    let c = command::parse(line, &e.store.meta()?.agents)?;
    if !c.runs_agents() {
        local(&e, c)?;
        return Ok(0);
    }
    disclose(&e)?;
    launch(&e, c, &tx);
    let mut code = 0;
    loop {
        match rx.recv()? {
            In::Event(Event::Message(m)) if json => println!("{}", serde_json::to_string(&m)?),
            In::Event(Event::Message(m)) => print_message(&m),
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
                eprintln!("{}", ui::dim(&format!("conversation {}", e.store.id())));
                return Ok(code);
            }
            In::Line(_) | In::Eof => {}
        }
    }
}

fn interactive(s: Store, cfg: CollaborationConfig) -> Result<i32> {
    let (tx, rx) = mpsc::channel();
    let e = engine_with(s, cfg, &tx)?;
    let tty = std::io::stdin().is_terminal();
    println!(
        "{} {}",
        ui::bold_cyan("rma chat"),
        ui::dim(&format!("{} · /help for commands", e.store.id()))
    );
    disclose(&e)?;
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
    let input = tx.clone();
    std::thread::spawn(move || {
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
    let mut eof = false;
    let mut waiting: VecDeque<String> = VecDeque::new();
    prompt(&e, tty)?;
    loop {
        match rx.recv()? {
            In::Event(Event::Message(m)) => print_message(&m),
            In::Event(ev) => {
                if let Some(l) = event_line(&ev) {
                    println!("{l}");
                }
            }
            In::Idle(r) => {
                busy = false;
                if let Err(x) = r {
                    println!("{} {x:#}", ui::fail_mark());
                }
                if let Some(command) = redirect.take() {
                    busy = true;
                    launch(&e, command, &tx);
                } else {
                    prompt(&e, tty)?;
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
                            "{} noted: the agents see it on their next turn",
                            m.id
                        ))
                    )
                }),
                c @ (Command::Direct { .. }
                | Command::Ask { .. }
                | Command::Reply { .. }
                | Command::Debate(_))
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
            if !busy {
                prompt(&e, tty)?;
            }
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

fn prompt(e: &Engine, tty: bool) -> Result<()> {
    if tty {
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
            " · {} round {}/{} {:?}",
            mode_name(r.mode),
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
        Command::Context => print!("{}", printable(&s.context()?.markdown())),
        Command::History(f) => {
            for m in f.apply(&s.messages()?) {
                print_message(m);
            }
        }
        Command::Show(id) => {
            let m = s.message(&id)?;
            print!("{}", printable(&store::markdown_message(&m)));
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

fn print_message(m: &Message) {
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
    if let Some(i) = m.content.rfind(NOTES_OPEN).filter(|_| m.sender != USER) {
        for l in m.content[i..]
            .lines()
            .filter(|l| !l.contains("notes>") && !l.trim().is_empty())
        {
            println!("{}", ui::dim(&format!("  · {}", printable(l.trim()))));
        }
    }
}

fn event_line(e: &Event) -> Option<String> {
    Some(match e {
        Event::Message(_) => return None,
        Event::Round { round, max } => ui::bold(&format!("\nRound {round}/{max}")),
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
        Event::Notice(n) => ui::dim(n),
    })
}
