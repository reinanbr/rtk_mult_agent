//! A conversation on disk.
//!
//! ```text
//! <data dir>/chats/<id>/
//! ├── session.json          mode, agents, current run
//! ├── messages.jsonl        every message, append-only
//! ├── context.jsonl         shared context changes, append-only
//! ├── context.md            views of the context, rewritten after each change
//! ├── hypotheses.json / decisions.json / disagreements.json
//! ├── pseudonyms.json       placeholder table, only with `anonymize`
//! ├── checkpoints/<name>/
//! └── agents/<name>/        state.json, last_prompt.md, outbox/ (manual agents)
//! ```
//!
//! Several processes may write (a chat, `rma chat import`, the HTTP bridge): appends and
//! read-modify-writes hold an exclusive lock on `lock`. A line without its newline is a
//! write that was cut short; readers ignore it and the next writer removes it.

use crate::context::{checked, Change, Context, Topic};
use crate::message::{format_id, now, parse_id, Draft, Message, Usage};
use anyhow::{bail, Context as _, Result};
use rma_core::config::{AgentAccess, CollabMode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Rounds left, or a round not finished (also after a crash).
    Open,
    Paused,
    Done,
    Stopped,
}

/// One discussion of one user message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub id: u32,
    pub mode: CollabMode,
    /// The user message under discussion.
    pub topic: String,
    pub agents: Vec<String>,
    /// Last round started.
    pub round: u32,
    pub max_rounds: u32,
    /// `/all`: one round, no moderator. `/round` adds rounds one by one.
    #[serde(default)]
    pub single: bool,
    /// Team mode: context version when the goal was given. Its tasks come after.
    #[serde(default)]
    pub base: usize,
    /// Fusion mode: work is done too, and the user hears one voice.
    #[serde(default)]
    pub one: bool,
    /// Room mode: like `one`, but everyone speaks in their own voice.
    #[serde(default)]
    pub room: bool,
    pub status: RunStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    #[serde(default)]
    pub anonymize: bool,
    pub id: String,
    pub title: String,
    pub created: String,
    pub updated: String,
    pub mode: CollabMode,
    pub agents: Vec<String>,
    /// Permission rules the user gave Claude Code in this conversation (`/allow`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    /// `/allow network`: Codex's commands may use the network and local ports.
    #[serde(default)]
    pub network: bool,
    /// Asked about it, the user said no.
    #[serde(default)]
    pub walled: bool,
    /// Project the agents may read, with `access = "read"`.
    pub project: Option<PathBuf>,
    #[serde(default)]
    pub run: Option<Run>,
    #[serde(default)]
    pub runs: u32,
    /// Started by an agent, over MCP.
    #[serde(default)]
    pub tied: bool,
    /// Conversation and checkpoint this one was restored from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_from: Option<String>,
    /// `/model`, `/effort`: chosen for an agent in this conversation, over its config.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub models: std::collections::BTreeMap<String, crate::models::Choice>,
}

/// What an agent has been sent, and its CLI's own session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentState {
    pub native_session: Option<String>,
    pub delivered: BTreeSet<u32>,
    /// Context versions it has been told about.
    pub context_seen: BTreeSet<usize>,
    /// Older messages it asked to see in full.
    pub wanted: BTreeSet<u32>,
    pub turns: u32,
    pub usage: Usage,
    /// Running total its CLI reported for the native session (Codex).
    pub native_total: Usage,
    /// Tokens the last turn read: the size of its context.
    pub last_input: u64,
    /// Access the native session had. It is not continued when that changes.
    pub access: Option<AgentAccess>,
    /// Model and effort of its last turn, as far as its CLI tells.
    #[serde(default)]
    pub used: crate::models::Choice,
    /// When its turn now going on began. Still there with nobody running it: the turn was
    /// cut off (the terminal closed, the machine stopped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working: Option<String>,
}

/// An append-only JSONL file and what was read of it.
struct Log<T> {
    path: PathBuf,
    items: Vec<T>,
    offset: u64,
}

impl<T: Serialize + DeserializeOwned> Log<T> {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            items: vec![],
            offset: 0,
        }
    }

    fn refresh(&mut self) -> Result<()> {
        let mut f = match File::open(&self.path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e).with_context(|| self.path.display().to_string()),
        };
        f.seek(SeekFrom::Start(self.offset))?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        let end = buf.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        for line in buf[..end].split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            self.items
                .push(serde_json::from_slice(line).with_context(|| {
                    format!(
                        "{}: entry {} is damaged",
                        self.path.display(),
                        self.items.len() + 1
                    )
                })?);
        }
        self.offset += end as u64;
        Ok(())
    }

    /// Call with the session lock held and after `refresh`.
    fn append(&mut self, item: T) -> Result<()> {
        let mut line = serde_json::to_vec(&item)?;
        line.push(b'\n');
        let mut f = private(OpenOptions::new().create(true).truncate(false).write(true))
            .open(&self.path)?;
        f.set_len(self.offset)?; // drops a line cut short by a crash
        f.seek(SeekFrom::Start(self.offset))?;
        f.write_all(&line)?;
        f.sync_data()?;
        self.offset += line.len() as u64;
        self.items.push(item);
        Ok(())
    }
}

struct Inner {
    messages: Log<Message>,
    changes: Log<Change>,
}

pub struct Store {
    dir: PathBuf,
    id: String,
    inner: Mutex<Inner>,
}

/// Held by the process that runs the agents of a conversation.
pub struct EngineLock(#[allow(dead_code)] File);

fn private(o: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o
}

pub(crate) fn private_dir(dir: &Path) -> Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir).with_context(|| dir.display().to_string())
}

pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    private(OpenOptions::new().create(true).truncate(true).write(true))
        .open(&tmp)
        .and_then(|mut f| f.write_all(bytes))
        .and_then(|()| fs::rename(&tmp, path))
        .with_context(|| path.display().to_string())
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let b = fs::read(path).with_context(|| path.display().to_string())?;
    serde_json::from_slice(&b).with_context(|| path.display().to_string())
}

fn valid_dir_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn new_session_id() -> String {
    let t: String = now().chars().filter(char::is_ascii_digit).collect();
    let r = rma_core::transport::new_token();
    format!("{}-{}-{}", &t[..8], &t[8..14], &r[..16])
}

// Never append to another conversation on an ID collision.
fn allocate(root: &Path) -> Result<(String, PathBuf)> {
    private_dir(root)?;
    let id = new_session_id();
    let dir = root.join(&id);
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut b = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(&dir)?;
    Ok((id, dir))
}

/// Conversations under `root`, most recently used first.
pub fn list(root: &Path) -> Vec<Meta> {
    let mut v: Vec<Meta> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| read_json(&e.path().join("session.json")).ok())
        .collect();
    v.sort_by(|a, b| (&b.updated, &b.id).cmp(&(&a.updated, &a.id)));
    v
}

/// The latest conversation about `project`, if the process running it died during its
/// work (the terminal closed): it and the agents whose turn was cut off.
pub fn cut_off(root: &Path, project: &Path) -> Option<(Meta, Vec<String>)> {
    let m = list(root)
        .into_iter()
        .find(|m| m.project.as_deref() == Some(project))?;
    let s = Store::open(root, &m.id).ok()?;
    let working: Vec<String> = m
        .agents
        .iter()
        .filter(|a| s.agent(a).is_ok_and(|st| st.working.is_some()))
        .cloned()
        .collect();
    let open = m.run.as_ref().is_some_and(|r| r.status == RunStatus::Open);
    if working.is_empty() && !open {
        return None;
    }
    // Open in another rma: at work, not cut off.
    let _lock = s.engine_lock().ok()?;
    Some((m, working))
}

/// Temporary files of conversations nobody has open and nobody used for a day.
pub fn sweep_tmp(root: &Path) {
    let day = std::time::Duration::from_secs(24 * 3600);
    for e in fs::read_dir(root).into_iter().flatten().flatten() {
        let tmp = e.path().join("tmp");
        let idle = fs::metadata(e.path().join("session.json"))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|d| d > day);
        if !idle || !tmp.exists() {
            continue;
        }
        let Some(id) = e.file_name().to_str().map(String::from) else {
            continue;
        };
        if let Ok(s) = Store::open(root, &id) {
            if let Ok(_lock) = s.engine_lock() {
                s.clear_tmp();
            }
        }
    }
}

/// A conversation id from an id, a unique prefix, or `None` for the most recent.
pub fn resolve(root: &Path, id: Option<&str>) -> Result<String> {
    let all = list(root);
    let Some(want) = id else {
        return match all.first() {
            Some(m) => Ok(m.id.clone()),
            None => bail!("no conversations yet: start one with `rma chat`"),
        };
    };
    if let Some(m) = all.iter().find(|m| m.id == want) {
        return Ok(m.id.clone());
    }
    let hits: Vec<_> = all.iter().filter(|m| m.id.starts_with(want)).collect();
    match hits[..] {
        [m] => Ok(m.id.clone()),
        [] => bail!("no conversation {want:?} (see `rma chat list`)"),
        _ => bail!("{want:?} matches {} conversations", hits.len()),
    }
}

impl Store {
    pub fn create(
        root: &Path,
        title: &str,
        mode: CollabMode,
        agents: Vec<String>,
        project: Option<PathBuf>,
    ) -> Result<Self> {
        let (id, dir) = allocate(root)?;
        let t = now();
        let meta = Meta {
            tied: false,
            allow: vec![],
            network: false,
            walled: false,
            anonymize: false,
            id: id.clone(),
            title: title.into(),
            created: t.clone(),
            updated: t,
            mode,
            agents,
            project,
            run: None,
            runs: 0,
            restored_from: None,
            models: Default::default(),
        };
        write_private(
            &dir.join("session.json"),
            &serde_json::to_vec_pretty(&meta)?,
        )?;
        Self::open(root, &id)
    }

    pub fn open(root: &Path, id: &str) -> Result<Self> {
        if !valid_dir_name(id) {
            bail!("bad conversation id {id:?}");
        }
        let dir = root.join(id);
        let s = Self {
            id: id.into(),
            inner: Mutex::new(Inner {
                messages: Log::new(dir.join("messages.jsonl")),
                changes: Log::new(dir.join("context.jsonl")),
            }),
            dir,
        };
        s.meta()?;
        drop(s.refreshed()?);
        Ok(s)
    }

    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn locked(&self) -> Result<File> {
        let f = private(OpenOptions::new().create(true).truncate(false).write(true))
            .open(self.dir.join("lock"))?;
        f.lock().context("lock the conversation")?;
        Ok(f)
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn refreshed(&self) -> Result<MutexGuard<'_, Inner>> {
        let mut i = self.inner();
        i.messages.refresh()?;
        i.changes.refresh()?;
        Ok(i)
    }

    /// Where the agents of this conversation and their commands write temporary files.
    pub fn tmp_dir(&self) -> PathBuf {
        self.dir.join("tmp")
    }

    /// What the user had typed and not sent, kept in case the terminal closes.
    pub fn save_typed(&self, text: &str) {
        let p = self.dir.join("typed.txt");
        if text.is_empty() {
            let _ = fs::remove_file(p);
        } else {
            let _ = write_private(&p, text.as_bytes());
        }
    }

    pub fn typed(&self) -> String {
        fs::read_to_string(self.dir.join("typed.txt")).unwrap_or_default()
    }

    /// Messages no agent has read yet and the user may still change.
    pub(crate) fn save_queue(&self, q: &[crate::engine::Queued]) -> Result<()> {
        let p = self.dir.join("queue.json");
        if !q.is_empty() {
            return write_private(&p, &serde_json::to_vec(q)?);
        }
        match fs::remove_file(p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    pub(crate) fn queue(&self) -> Vec<crate::engine::Queued> {
        fs::read(self.dir.join("queue.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Empty the temporary directory: builds and downloads of earlier turns.
    pub fn clear_tmp(&self) {
        let _ = fs::remove_dir_all(self.tmp_dir());
    }

    /// Only one process at a time may run the agents.
    pub fn engine_lock(&self) -> Result<EngineLock> {
        let f = private(OpenOptions::new().create(true).truncate(false).write(true))
            .open(self.dir.join("engine.lock"))?;
        // A child process another thread is starting holds a copy of a lock we just
        // released, until its `exec`: "taken" is only believed if it lasts.
        let start = std::time::Instant::now();
        loop {
            match f.try_lock() {
                Ok(()) => return Ok(EngineLock(f)),
                Err(fs::TryLockError::WouldBlock)
                    if start.elapsed() < std::time::Duration::from_millis(500) =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(fs::TryLockError::WouldBlock) => {
                    bail!("conversation {} is open in another rma chat", self.id)
                }
                Err(fs::TryLockError::Error(e)) => return Err(e).context("lock the conversation"),
            }
        }
    }

    pub fn meta(&self) -> Result<Meta> {
        read_json(&self.dir.join("session.json"))
    }

    pub fn update_meta(&self, f: impl FnOnce(&mut Meta)) -> Result<Meta> {
        let _l = self.locked()?;
        let mut m = self.meta()?;
        f(&mut m);
        m.updated = now();
        write_private(
            &self.dir.join("session.json"),
            &serde_json::to_vec_pretty(&m)?,
        )?;
        Ok(m)
    }

    // ------------------------------------------------------------ messages

    /// Store a message; `None` if its `dedup_key` is already there. Secret-like values
    /// are replaced first.
    pub fn post(&self, d: Draft) -> Result<Option<Message>> {
        let _l = self.locked()?;
        let mut i = self.refreshed()?;
        if d.dedup_key.is_some() && i.messages.items.iter().any(|m| m.dedup_key == d.dedup_key) {
            return Ok(None);
        }
        let reply_to = match &d.reply_to {
            Some(r) => match find(&i.messages.items, r) {
                Some(m) => Some(m.id.clone()),
                None => bail!("no message {r}"),
            },
            None => None,
        };
        let seq = i.messages.items.last().map_or(0, Message::seq) + 1;
        let m = Message {
            id: format_id(seq),
            conversation_id: self.id.clone(),
            sender: d.sender,
            recipients: d.recipients,
            kind: d.kind,
            reply_to,
            round: d.round,
            run: d.run,
            content: rma_core::redact::redact(&d.content).0,
            timestamp: now(),
            origin: d.origin,
            usage: d.usage,
            dedup_key: d.dedup_key,
            model: d.model,
        };
        i.messages.append(m.clone())?;
        Ok(Some(m))
    }

    pub fn messages(&self) -> Result<Vec<Message>> {
        Ok(self.refreshed()?.messages.items.clone())
    }

    pub fn message(&self, id: &str) -> Result<Message> {
        find(&self.refreshed()?.messages.items, id)
            .cloned()
            .with_context(|| format!("no message {id}"))
    }

    // ------------------------------------------------------------ context

    pub fn change(&self, change: Change) -> Result<Context> {
        let change = checked(match change {
            Change::Add {
                topic,
                author,
                text,
                source,
                about,
                to,
            } => Change::Add {
                topic,
                author,
                text: rma_core::redact::redact(&text).0,
                source,
                about,
                to,
            },
            Change::Close { id, author, note } => Change::Close {
                id,
                author,
                note: note.map(|n| rma_core::redact::redact(&n).0),
            },
            Change::Mark {
                id,
                author,
                state,
                note,
                to,
            } => Change::Mark {
                id,
                author,
                state,
                note: note.map(|n| rma_core::redact::redact(&n).0),
                to,
            },
        })?;
        let _l = self.locked()?;
        let mut i = self.refreshed()?;
        if let Change::Close { id, .. } | Change::Mark { id, .. } = &change {
            if Context::replay(&i.changes.items).get(id).is_none() {
                bail!("no context entry {id}");
            }
        }
        i.changes.append(change)?;
        let c = Context::replay(&i.changes.items);
        self.write_views(&c)?;
        Ok(c)
    }

    pub fn context(&self) -> Result<Context> {
        Ok(Context::replay(&self.refreshed()?.changes.items))
    }

    /// The whole log; change `n` (from 1) made version `n`.
    pub fn changes(&self) -> Result<Vec<Change>> {
        Ok(self.refreshed()?.changes.items.clone())
    }

    fn write_views(&self, c: &Context) -> Result<()> {
        write_private(&self.dir.join("context.md"), c.markdown().as_bytes())?;
        for (file, topic) in [
            ("hypotheses.json", Topic::Hypothesis),
            ("decisions.json", Topic::Decision),
            ("disagreements.json", Topic::Disagreement),
        ] {
            let v: Vec<_> = c.entries.iter().filter(|e| e.topic == topic).collect();
            write_private(&self.dir.join(file), &serde_json::to_vec_pretty(&v)?)?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ agents

    pub fn agent_dir(&self, name: &str) -> Result<PathBuf> {
        if !valid_dir_name(name) {
            bail!("bad agent name {name:?}");
        }
        let d = self.dir.join("agents").join(name);
        private_dir(&d)?;
        Ok(d)
    }

    pub fn agent(&self, name: &str) -> Result<AgentState> {
        let p = self.agent_dir(name)?.join("state.json");
        if p.exists() {
            read_json(&p)
        } else {
            Ok(AgentState::default())
        }
    }

    pub fn update_agent(&self, name: &str, f: impl FnOnce(&mut AgentState)) -> Result<AgentState> {
        let _l = self.locked()?;
        let mut s = self.agent(name)?;
        f(&mut s);
        write_private(
            &self.agent_dir(name)?.join("state.json"),
            &serde_json::to_vec_pretty(&s)?,
        )?;
        Ok(s)
    }

    pub fn total_usage(&self) -> Result<Usage> {
        let mut u = Usage::default();
        for m in &self.refreshed()?.messages.items {
            u.add(m.usage.unwrap_or_default());
        }
        Ok(u)
    }

    pub fn pseudonyms(&self) -> Result<crate::privacy::Pseudonyms> {
        let p = self.dir.join("pseudonyms.json");
        if p.exists() {
            read_json(&p)
        } else {
            Ok(Default::default())
        }
    }

    /// [`crate::privacy::Pseudonyms::hide`] with the session's table.
    pub fn hide(&self, text: &str, terms: &[String]) -> Result<String> {
        let _l = self.locked()?;
        let mut t = self.pseudonyms()?;
        let before = t.len();
        let out = t.hide(text, terms);
        if t.len() != before {
            write_private(
                &self.dir.join("pseudonyms.json"),
                &serde_json::to_vec_pretty(&t)?,
            )?;
        }
        Ok(out)
    }

    // ------------------------------------------------------------ checkpoints, export

    /// Copy the conversation as it is now. Returns the checkpoint's name.
    pub fn checkpoint(&self, name: Option<&str>) -> Result<String> {
        let _l = self.locked()?;
        let n = self.refreshed()?.messages.items.len();
        let name = name.map_or_else(|| format!("at-{}", format_id(n as u32)), String::from);
        if !valid_dir_name(&name) {
            bail!("checkpoint names use letters, digits, - and _");
        }
        let to = self.dir.join("checkpoints").join(&name);
        if to.exists() {
            bail!("checkpoint {name} exists");
        }
        private_dir(&to)?;
        copy_session(&self.dir, &to)?;
        Ok(name)
    }

    pub fn checkpoints(&self) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(self.dir.join("checkpoints"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        v.sort();
        v
    }

    /// Start a new conversation from a checkpoint; this one stays as it is. Agents start
    /// new CLI sessions there: their old ones know what was said after the checkpoint.
    pub fn restore(&self, root: &Path, name: &str) -> Result<Store> {
        let from = self.dir.join("checkpoints").join(name);
        if !valid_dir_name(name) || !from.join("session.json").exists() {
            bail!(
                "no checkpoint {name:?} (there are: {})",
                self.checkpoints().join(", ")
            );
        }
        let (id, dir) = allocate(root)?;
        copy_session(&from, &dir)?;
        // The fork has its own namespace. Keep IDs and reply edges within it.
        let mut log = Log::<Message>::new(dir.join("messages.jsonl"));
        log.refresh()?;
        if !log.items.is_empty() {
            let mut bytes = Vec::new();
            for mut msg in log.items {
                msg.conversation_id.clone_from(&id);
                serde_json::to_writer(&mut bytes, &msg)?;
                bytes.push(b'\n');
            }
            write_private(&log.path, &bytes)?;
        }
        let mut m: Meta = read_json(&dir.join("session.json"))?;
        m.id = id.clone();
        m.updated = now();
        m.restored_from = Some(format!("{}/{name}", self.id));
        write_private(&dir.join("session.json"), &serde_json::to_vec_pretty(&m)?)?;
        let s = Store::open(root, &id)?;
        for a in &m.agents {
            s.update_agent(a, |st| {
                *st = AgentState {
                    usage: st.usage,
                    turns: st.turns,
                    ..Default::default()
                }
            })?;
        }
        Ok(s)
    }

    pub fn export_json(&self) -> Result<String> {
        let mut agents = BTreeMap::new();
        for a in self.meta()?.agents {
            let u = self.agent(&a)?.usage;
            agents.insert(a, u);
        }
        let c = self.context()?;
        Ok(serde_json::to_string_pretty(&serde_json::json!({
            "session": self.meta()?,
            "context": { "version": c.version, "entries": c.entries },
            "messages": self.messages()?,
            "usage": agents,
        }))?)
    }

    pub fn export_markdown(&self) -> Result<String> {
        let m = self.meta()?;
        let mut out = format!(
            "# {}\n\n- Conversation: `{}`\n- Started: {}\n- Agents: {}\n\n{}\n# Messages\n",
            if m.title.is_empty() {
                "Conversation"
            } else {
                &m.title
            },
            m.id,
            m.created,
            m.agents.join(", "),
            self.context()?.markdown().replacen("# ", "## ", 1)
        );
        for m in self.messages()? {
            out.push_str(&markdown_message(&m));
        }
        Ok(out)
    }
}

pub fn markdown_message(m: &Message) -> String {
    let mut h = format!(
        "\n## {} · {} → {} · {}",
        m.id,
        m.sender,
        m.recipients.join(", "),
        m.kind
    );
    if let Some(r) = &m.reply_to {
        h.push_str(&format!(" · re {r}"));
    }
    if m.round > 0 {
        h.push_str(&format!(" · round {}", m.round));
    }
    if let Some(o) = &m.origin {
        h.push_str(&format!(" · from {o}"));
    }
    format!("{h}\n\n*{}*\n\n{}\n", m.timestamp, m.content.trim())
}

pub fn find<'a>(ms: &'a [Message], id: &str) -> Option<&'a Message> {
    let n = parse_id(id)?;
    ms.iter().find(|m| m.seq() == n)
}

fn copy_session(from: &Path, to: &Path) -> Result<()> {
    for f in [
        "session.json",
        "messages.jsonl",
        "context.jsonl",
        "context.md",
        "hypotheses.json",
        "decisions.json",
        "disagreements.json",
        "pseudonyms.json",
    ] {
        if from.join(f).exists() {
            write_private(&to.join(f), &fs::read(from.join(f))?)?;
        }
    }
    for e in fs::read_dir(from.join("agents"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let src = e.path().join("state.json");
        if src.exists() {
            let d = to.join("agents").join(e.file_name());
            private_dir(&d)?;
            write_private(&d.join("state.json"), &fs::read(src)?)?;
        }
    }
    Ok(())
}

/// Delete a conversation and everything in it.
pub fn delete(root: &Path, id: &str) -> Result<()> {
    let s = Store::open(root, id)?;
    let _l = s.engine_lock()?;
    fs::remove_dir_all(s.dir()).with_context(|| s.dir().display().to_string())
}
