//! The bottom of the terminal during a chat: what each agent is doing, and a box to write
//! in that stays there while they work. Everything else scrolls above it.

use super::live::{took, Line, Live, Mark};
use super::out;
use super::render::{visible, Renderer};
use crate::ui;
use anyhow::Result;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::{event, execute, terminal};
use rma_collab::activity::{Activity, PlanState};
use rma_collab::command;
use rma_collab::context::Entry;
use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Suggestions shown at a time.
const MENU: usize = 6;

/// What a key means to the chat.
#[derive(Debug, PartialEq)]
pub enum Act {
    Edited,
    Send(String),
    /// Ctrl+C with nothing written, or Esc.
    Interrupt,
    /// Ctrl+O: the steps of the work, or only the results.
    Details,
    /// Ctrl+T: every task and plan, or a line of them.
    Tasks,
    /// Ctrl+L: the whole panel again.
    Redraw,
    /// Ctrl+G: write in the user's own editor.
    Editor,
    /// ↑ in an empty box while messages wait: the last of them, to change it.
    Unqueue,
    Quit,
}

/// The text being written.
#[derive(Default)]
pub struct Editor {
    text: String,
    /// Byte position in `text`.
    cur: usize,
    history: Vec<String>,
    /// Entry of `history` shown, counted from its end; 0 = what the user is writing.
    back: usize,
    draft: String,
    /// Suggestion chosen with the arrows.
    pick: usize,
    agents: Vec<String>,
    project: Option<PathBuf>,
    /// The project's files, listed when the first `@` is typed.
    files: Option<Vec<String>>,
    /// The keys are listed: `?` in an empty box.
    help: bool,
    /// Ctrl+R: looking for something sent before.
    search: Option<Search>,
    /// Messages wait for the agents: ↑ takes the last one back.
    queued: bool,
}

/// A search in what was sent before.
struct Search {
    query: String,
    /// Which of the matches, the newest being 0.
    nth: usize,
    /// What was being written, for Esc.
    draft: String,
}

/// Something to complete what is being written with.
#[derive(Debug, Clone, PartialEq)]
struct Hint {
    insert: String,
    about: String,
}

/// Files of a git project, as git lists them (ignored ones left out).
fn files_of(dir: &Path) -> Vec<String> {
    let o = std::process::Command::new("git")
        .args(["ls-files", "-co", "--exclude-standard", "-z"])
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .output();
    let Ok(o) = o else {
        return vec![];
    };
    String::from_utf8_lossy(&o.stdout)
        .split('\0')
        .filter(|f| !f.is_empty() && !f.contains(char::is_control))
        .take(50_000)
        .map(String::from)
        .collect()
}

impl Editor {
    fn insert(&mut self, s: &str) {
        self.text.insert_str(self.cur, s);
        self.cur += s.len();
    }

    fn left(&self) -> usize {
        self.text[..self.cur]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn right(&self) -> usize {
        self.text[self.cur..]
            .chars()
            .next()
            .map_or(self.cur, |c| self.cur + c.len_utf8())
    }

    fn word_left(&self) -> usize {
        let t = self.text[..self.cur].trim_end();
        t.char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(i, c)| i + c.len_utf8())
    }

    fn word_right(&self) -> usize {
        let rest = &self.text[self.cur..];
        let skip = rest.len() - rest.trim_start().len();
        rest[skip..]
            .find(char::is_whitespace)
            .map_or(self.text.len(), |i| self.cur + skip + i)
    }

    fn delete(&mut self, from: usize, to: usize) {
        self.text.replace_range(from..to, "");
        self.cur = from;
    }

    fn recall(&mut self, back: usize) {
        if back > self.history.len() {
            return;
        }
        if self.back == 0 {
            self.draft = self.text.clone();
        }
        self.back = back;
        self.text = match back {
            0 => std::mem::take(&mut self.draft),
            n => self.history[self.history.len() - n].clone(),
        };
        self.cur = self.text.len();
    }

    /// What was sent before and has `query` in it, the newest first, each once.
    fn matches(&self, query: &str) -> Vec<&String> {
        let q = query.to_lowercase();
        let mut out: Vec<&String> = vec![];
        for h in self.history.iter().rev() {
            if h.to_lowercase().contains(&q) && !out.contains(&h) {
                out.push(h);
            }
        }
        out
    }

    /// A key while searching. False: the search is over and the key still counts.
    fn searching(&mut self, k: KeyEvent, ctrl: bool, alt: bool) -> bool {
        let Some(mut s) = self.search.take() else {
            return false;
        };
        match k.code {
            KeyCode::Esc => {
                self.replace(s.draft);
                return true;
            }
            KeyCode::Char('c' | 'g') if ctrl => {
                self.replace(s.draft);
                return true;
            }
            KeyCode::Enter | KeyCode::Tab => return true,
            KeyCode::Char('r') if ctrl => s.nth += 1,
            KeyCode::Backspace => {
                s.query.pop();
                s.nth = 0;
            }
            KeyCode::Char(c) if ctrl == alt => {
                s.query.push(c);
                s.nth = 0;
            }
            // Arrows and the rest: what was found is edited from here on.
            _ => return false,
        }
        let found = self.matches(&s.query);
        s.nth = s.nth.min(found.len().saturating_sub(1));
        let shown = match found.get(s.nth) {
            Some(t) if !s.query.is_empty() => (*t).clone(),
            _ => s.draft.clone(),
        };
        self.replace(shown);
        self.search = Some(s);
        true
    }

    pub fn replace(&mut self, text: String) {
        self.text = text;
        self.cur = self.text.len();
        self.back = 0;
    }

    /// The word being written at the cursor.
    fn word(&self) -> (usize, &str) {
        let from = self.text[..self.cur]
            .rfind(char::is_whitespace)
            .map_or(0, |i| {
                i + self.text[i..].chars().next().map_or(1, char::len_utf8)
            });
        (from, &self.text[from..self.cur])
    }

    /// Commands or files that fit what is being written.
    fn hints(&self) -> Vec<Hint> {
        let (from, word) = self.word();
        if let Some(part) = word.strip_prefix('@') {
            let part = part.to_lowercase();
            let mut found: Vec<_> = self
                .files
                .iter()
                .flatten()
                .filter_map(|f| {
                    let low = f.to_lowercase();
                    let name = low.rsplit('/').next().unwrap_or(&low);
                    low.contains(&part)
                        .then(|| (!name.starts_with(&part), f.len(), f))
                })
                .collect();
            found.sort();
            return found
                .into_iter()
                .take(MENU)
                .map(|(.., f)| Hint {
                    insert: format!("@{f} "),
                    about: String::new(),
                })
                .collect();
        }
        if from != 0 || !word.starts_with('/') || self.cur != self.text.len() {
            return vec![];
        }
        let mut out: Vec<Hint> = vec![];
        for l in command::HELP.lines().filter(|l| l.starts_with("  /")) {
            let parts: Vec<_> = l
                .split("  ")
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .collect();
            let about = parts.iter().rev().find(|p| !p.starts_with('/'));
            for c in parts.iter().filter(|p| p.starts_with('/')) {
                let (name, args) = c.split_once(' ').unwrap_or((c, ""));
                if name.starts_with(word) && !name.contains('<') {
                    let about = about.map_or("", |a| a);
                    out.push(Hint {
                        insert: format!("{name} "),
                        about: format!("{args}  {about}").trim().into(),
                    });
                }
            }
        }
        for a in &self.agents {
            let name = format!("/{a}");
            if name.starts_with(word) {
                out.push(Hint {
                    insert: format!("{name} "),
                    about: format!("<text>  only {a} answers"),
                });
            }
        }
        out
    }

    fn accept(&mut self, h: &Hint) {
        let (from, _) = self.word();
        self.text.replace_range(from..self.cur, &h.insert);
        self.cur = from + h.insert.len();
        self.pick = 0;
    }

    pub fn paste(&mut self, s: &str) {
        self.search = None;
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        let s: String = s
            .replace('\t', "    ")
            .chars()
            .filter(|c| *c == '\n' || !c.is_control())
            .collect();
        self.insert(&s);
    }

    pub fn key(&mut self, k: KeyEvent) -> Act {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        let end = self.text.len();
        if self.searching(k, ctrl, alt) {
            return Act::Edited;
        }
        // Any key hides the list of keys; `?` in an empty box shows it.
        let help = std::mem::take(&mut self.help);
        if k.code == KeyCode::Char('?') && self.text.is_empty() && !ctrl && !alt {
            self.help = !help;
            return Act::Edited;
        }
        let hints = self.hints();
        let chosen = hints.get(self.pick.min(hints.len().saturating_sub(1)));
        match (k.code, chosen) {
            (KeyCode::Tab, Some(h)) => {
                self.accept(h);
                return Act::Edited;
            }
            (KeyCode::Up, Some(_)) => {
                self.pick = self.pick.min(hints.len() - 1).saturating_sub(1);
                return Act::Edited;
            }
            (KeyCode::Down, Some(_)) => {
                self.pick = (self.pick + 1).min(hints.len() - 1);
                return Act::Edited;
            }
            // An unfinished command would only be an error.
            (KeyCode::Enter, Some(h))
                if self.text.starts_with('/')
                    && !hints.iter().any(|h| h.insert.trim() == self.text) =>
            {
                self.accept(h);
                return Act::Edited;
            }
            _ => self.pick = 0,
        }
        match k.code {
            KeyCode::Enter if alt || shift => self.insert("\n"),
            KeyCode::Char('j') if ctrl => self.insert("\n"),
            KeyCode::Enter => {
                let t = std::mem::take(&mut self.text);
                (self.cur, self.back) = (0, 0);
                if t.trim().is_empty() {
                    return Act::Edited;
                }
                if self.history.last() != Some(&t) {
                    self.history.push(t.clone());
                }
                return Act::Send(t);
            }
            KeyCode::Char('c') if ctrl => {
                if self.text.is_empty() {
                    return Act::Interrupt;
                }
                self.delete(0, end);
                self.back = 0;
            }
            KeyCode::Esc => return Act::Interrupt,
            KeyCode::Char('d') if ctrl => {
                if self.text.is_empty() {
                    return Act::Quit;
                }
                self.delete(self.cur, self.right());
            }
            KeyCode::Char('a') if ctrl => self.cur = 0,
            KeyCode::Char('e') if ctrl => self.cur = end,
            KeyCode::Char('u') if ctrl => self.delete(0, self.cur),
            KeyCode::Char('k') if ctrl => self.delete(self.cur, end),
            KeyCode::Char('w') if ctrl => self.delete(self.word_left(), self.cur),
            KeyCode::Backspace if alt || ctrl => self.delete(self.word_left(), self.cur),
            KeyCode::Backspace => self.delete(self.left(), self.cur),
            KeyCode::Delete => self.delete(self.cur, self.right()),
            KeyCode::Left if ctrl || alt => self.cur = self.word_left(),
            KeyCode::Right if ctrl || alt => self.cur = self.word_right(),
            KeyCode::Left => self.cur = self.left(),
            KeyCode::Right => self.cur = self.right(),
            KeyCode::Home => self.cur = 0,
            KeyCode::End => self.cur = end,
            KeyCode::Up if self.queued && self.text.is_empty() => return Act::Unqueue,
            KeyCode::Up => self.recall(self.back + 1),
            KeyCode::Down if self.back > 0 => self.recall(self.back - 1),
            KeyCode::Char('o') if ctrl => return Act::Details,
            KeyCode::Char('t') if ctrl => return Act::Tasks,
            KeyCode::Char('l') if ctrl => return Act::Redraw,
            KeyCode::Char('g') if ctrl => return Act::Editor,
            KeyCode::Char('r') if ctrl => {
                self.search = Some(Search {
                    query: String::new(),
                    nth: 0,
                    draft: self.text.clone(),
                });
            }
            // AltGr arrives as Ctrl+Alt on Windows and writes characters.
            KeyCode::Char(c) if ctrl == alt => self.insert(c.encode_utf8(&mut [0; 4])),
            _ => {}
        }
        if self.files.is_none() && self.word().1.starts_with('@') {
            self.files = Some(self.project.as_deref().map_or(vec![], files_of));
        }
        Act::Edited
    }

    /// Rows of at most `width` columns, and the cursor's row and column in them.
    fn layout(&self, width: usize) -> (Vec<String>, usize, usize) {
        let mut rows = vec![String::new()];
        let (mut col, mut at) = (0, (0, 0));
        for (i, c) in self.text.char_indices() {
            let w = c.width().unwrap_or(0);
            if c != '\n' && col + w > width {
                rows.push(String::new());
                col = 0;
            }
            if i == self.cur {
                at = (rows.len() - 1, col);
            }
            if c == '\n' {
                rows.push(String::new());
                col = 0;
            } else if let Some(r) = rows.last_mut() {
                r.push(c);
                col += w;
            }
        }
        if self.cur == self.text.len() {
            if col >= width {
                rows.push(String::new());
                col = 0;
            }
            at = (rows.len() - 1, col);
        }
        (rows, at.0, at.1)
    }
}

/// At most `width` columns of `s`.
fn cut(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.into();
    }
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut w = 1;
    for c in s.chars() {
        w += c.width().unwrap_or(0);
        if w > width {
            break;
        }
        out.push(c);
    }
    out + "…"
}

/// Raw input, but "\n" still starts a new line for other programs, and pastes in one piece.
fn raw() -> Result<()> {
    terminal::enable_raw_mode()?;
    #[cfg(unix)]
    {
        use rustix::termios::{tcgetattr, tcsetattr, OptionalActions, OutputModes};
        let tty = std::io::stdin();
        let mut t = tcgetattr(&tty)?;
        t.output_modes |= OutputModes::OPOST | OutputModes::ONLCR;
        tcsetattr(&tty, OptionalActions::Now, &t)?;
    }
    execute!(std::io::stdout(), event::EnableBracketedPaste)?;
    Ok(())
}

/// What the user may set about the panel (`[collaboration.screen]`).
#[derive(Default)]
pub struct Look {
    pub reduced_motion: bool,
}

/// Frames for what agents do are at least this far apart (a key is drawn at once).
const FRAME: Duration = Duration::from_millis(40);

pub struct Screen {
    pub editor: Editor,
    live: BTreeMap<String, Live>,
    /// Size of each agent's session, and of its window where its CLI tells.
    pub context: BTreeMap<String, (u64, Option<u64>)>,
    /// Mode, round and tokens; read from disk, so only when they change.
    pub status: String,
    pub busy: bool,
    /// Every step is printed.
    pub details: bool,
    /// A question to the user that must not scroll away, and its answers: what is sent
    /// for each, and what it means.
    pub pinned: String,
    pub answers: Vec<(&'static str, String)>,
    /// Answer chosen with the arrows.
    answer: usize,
    asked: Instant,
    /// The team's tasks, a line each, kept up to date in place.
    pub tasks: Vec<String>,
    /// All of them are shown, and the agents' plans (Ctrl+T).
    pub open_tasks: bool,
    /// The team's tasks as they were last sent.
    pub board: Vec<Entry>,
    /// The team turn each agent is in: what it does, and the tasks it is about.
    working: BTreeMap<String, (String, Vec<String>)>,
    /// Messages typed while they work, not read by any agent yet.
    queue: Vec<String>,
    /// Name on the box.
    title: String,
    look: Look,
    /// Seconds the spinner and the clocks have moved on.
    ticks: usize,
    out: Renderer,
    drawn: Instant,
    /// Something changed since the last frame.
    dirty: bool,
}

/// How much of each part the panel has room for, cut in this order.
#[derive(Clone, Copy)]
struct Room {
    tail: usize,
    steps: usize,
    tasks: usize,
    words: usize,
}

impl Room {
    /// A line less of the first part that has one. False: nothing left to cut.
    fn cut(&mut self) -> bool {
        for n in [
            &mut self.tail,
            &mut self.steps,
            &mut self.tasks,
            &mut self.words,
        ] {
            if *n > 0 {
                *n -= 1;
                return true;
            }
        }
        false
    }
}

impl Screen {
    fn new(title: &str, editor: Editor, look: Look) -> Screen {
        Screen {
            editor,
            live: BTreeMap::new(),
            context: BTreeMap::new(),
            status: String::new(),
            busy: false,
            details: false,
            pinned: String::new(),
            answers: vec![],
            answer: 0,
            asked: Instant::now(),
            tasks: vec![],
            open_tasks: false,
            board: vec![],
            working: BTreeMap::new(),
            queue: vec![],
            title: title.into(),
            look,
            ticks: 0,
            out: Renderer::default(),
            drawn: Instant::now(),
            dirty: true,
        }
    }

    /// `None` where only plain lines work (pipes, dumb terminals).
    pub fn open(
        title: &str,
        agents: Vec<String>,
        project: Option<PathBuf>,
        history: Vec<String>,
        look: Look,
    ) -> Result<Option<Screen>> {
        let dumb = std::env::var_os("TERM").is_some_and(|t| t == "dumb");
        if !std::io::stdin().is_terminal()
            || !std::io::stdout().is_terminal()
            || dumb
            || (cfg!(windows) && !ui::enabled())
        {
            return Ok(None);
        }
        let editor = Editor {
            agents,
            project,
            history,
            ..Editor::default()
        };
        #[cfg(unix)]
        restore_when_stopped();
        raw()?;
        let s = Screen::new(title, editor, look);
        out::hold();
        Ok(Some(s))
    }

    /// Give the terminal to another program for as long as `f` runs.
    pub fn lend<T>(&mut self, f: impl FnOnce() -> T) -> Result<T> {
        self.write(vec![], (0, 0))?;
        restore(&mut std::io::stdout());
        let r = f();
        raw()?;
        // Whatever it left: the panel starts on a line of its own.
        self.out = Renderer::default();
        self.dirty = true;
        Ok(r)
    }

    /// What is in the box, not sent yet.
    pub fn typed(&self) -> &str {
        match &self.editor.search {
            Some(s) => &s.draft,
            None => &self.editor.text,
        }
    }

    /// Put back what was in the box when the terminal closed.
    pub fn retype(&mut self, text: &str) {
        self.editor.replace(text.into());
    }

    pub fn queued(&mut self, messages: Vec<String>) {
        self.editor.queued = !messages.is_empty();
        self.queue = messages;
    }

    pub fn started(&mut self, agent: &str) {
        self.live.insert(agent.into(), Live::new());
    }

    /// A step that is over is returned in words. `aloud`: what the agent writes is for
    /// the user to see.
    pub fn activity(&mut self, agent: &str, a: &Activity, aloud: bool) -> Option<(Mark, String)> {
        if let Activity::Context { used, window } = a {
            let was = self.context.get(agent).and_then(|(_, w)| *w);
            self.context.insert(agent.into(), (*used, window.or(was)));
        }
        self.live.get_mut(agent)?.act(a, aloud)
    }

    /// The agent's message went to the conversation.
    pub fn said(&mut self, agent: &str) {
        if let Some(l) = self.live.get_mut(agent) {
            l.said();
        }
    }

    /// A team turn begins.
    pub fn step(&mut self, agent: &str, what: &str, ids: &[String]) {
        self.working
            .insert(agent.into(), (what.into(), ids.to_vec()));
    }

    /// Tasks an agent is on now.
    pub fn working_ids(&self) -> Vec<String> {
        self.working.values().flat_map(|(_, i)| i.clone()).collect()
    }

    /// Why an agent of the team has nothing to do now.
    fn waits(&self, agent: &str) -> String {
        let busy: Vec<_> = self
            .working
            .iter()
            .flat_map(|(a, (_, ids))| ids.iter().map(move |i| (i, a)))
            .collect();
        let mine = self
            .board
            .iter()
            .find(|e| e.open && e.to.as_deref() == Some(agent));
        let Some(mine) = mine else {
            return "no task of its own left: it reviews and checks what is done".into();
        };
        let first = self
            .board
            .iter()
            .take_while(|e| e.id != mine.id)
            .find_map(|e| busy.iter().find(|(i, _)| **i == e.id));
        match first {
            Some((i, a)) => format!("{} comes after {i}, which {a} is on", mine.id),
            None => format!("{} is next", mine.id),
        }
    }

    /// The agent's turn is over: what it did, in a few words.
    pub fn finished(&mut self, agent: &str) -> String {
        self.working.remove(agent);
        self.live
            .remove(agent)
            .map_or(String::new(), |l| l.summary())
    }

    pub fn idle(&mut self) {
        self.unpin();
        self.tasks.clear();
        self.board.clear();
        self.working.clear();
        self.busy = false;
        self.live.clear();
    }

    pub fn pin(&mut self, question: String, answers: Vec<(&'static str, String)>) {
        (self.pinned, self.answers, self.answer) = (question, answers, 0);
        self.asked = Instant::now();
    }

    pub fn unpin(&mut self) {
        self.pinned.clear();
        self.answers.clear();
    }

    /// The tasks in a line: how many are through and which are being worked on.
    fn tasks_line(&self) -> String {
        let done = self.board.iter().filter(|e| !e.open).count();
        let on = self.working_ids();
        let now: Vec<String> = (self.board.iter())
            .filter(|e| on.contains(&e.id))
            .map(|e| {
                let t = e.text.replace("[parallel] ", "").replace('\n', " ");
                format!("{} {t}", e.id)
            })
            .collect();
        let now = if now.is_empty() {
            String::new()
        } else {
            format!(" · doing {}", now.join(", "))
        };
        format!(" ◦ tasks {done}/{}{now} · ctrl+t", self.board.len())
    }

    /// An agent at work: a header saying what it does and, under it, in a tree, its last
    /// steps, the end of a slow command's output and of what it writes.
    fn agent(&self, a: &str, l: &Live, pad: &str, spin: &str, w: usize, room: Room) -> Vec<String> {
        let lines = l.lines(room.steps, room.tail, room.words, w.saturating_sub(7));
        let doing = match l.lines(1, 0, 0, w).pop() {
            // No room for the tree: the step itself says it.
            Some(now) if room.steps == 0 && now.mark == Mark::Going => now.text,
            _ => l.header(),
        };
        let mut info = vec![self.clock(l.since.elapsed())];
        let done = l.summary();
        if !done.is_empty() {
            info.push(done);
        }
        match self.context.get(a) {
            Some((used, Some(all))) if *all > 0 => {
                info.push(format!("context {}%", (used * 100 / all).min(100)));
            }
            Some((used, _)) => info.push(format!("context {}", ui::human(*used))),
            None => {}
        }
        if let Some(d) = l.silent() {
            info.push(format!("no news for {}", self.clock(d)));
        }
        let mut head = format!(" {spin} {a}{pad}  {doing}");
        if let Some((what, _)) = self.working.get(a) {
            head.push_str(&format!(" · {what}"));
        }
        let head = cut(&head, w.saturating_sub(4));
        let info = cut(
            &format!(" · {}", info.join(" · ")),
            w.saturating_sub(head.width()),
        );
        let mut out = vec![format!("{}{}", super::tint(a, &head), ui::dim(&info))];
        let mut under: Vec<(Option<Mark>, String, String, Vec<String>)> = vec![];
        if let Some(p) = l.plan_line().filter(|_| room.steps > 0) {
            under.push((None, p, String::new(), vec![]));
        }
        for Line {
            mark,
            text,
            age,
            tail,
        } in lines
        {
            let age = age
                .filter(|d| d.as_secs() >= 3)
                .map_or(String::new(), |d| format!("  {}", self.clock(d)));
            under.push((Some(mark), text, age, tail));
        }
        let last = under.len().saturating_sub(1);
        for (i, (mark, text, age, tail)) in under.into_iter().enumerate() {
            let tree = if i == last { "   └ " } else { "   ├ " };
            let sign = match mark {
                Some(Mark::Ok) => "✓ ",
                Some(Mark::Failed) => "✗ ",
                Some(Mark::Going) => "▸ ",
                None => "◦ ",
            };
            let text = cut(&text, w.saturating_sub(tree.width() + 2 + age.width()));
            out.push(match mark {
                Some(Mark::Going) => {
                    format!(
                        "{}{text}{}",
                        ui::dim(&format!("{tree}{sign}")),
                        ui::dim(&age)
                    )
                }
                Some(Mark::Failed) => {
                    format!("{}{}{text}", ui::dim(tree), ui::red(sign))
                }
                _ => ui::dim(&format!("{tree}{sign}{text}")),
            });
            let bar = if i == last { "       " } else { "   │   " };
            let fit = w.saturating_sub(bar.width());
            out.extend(
                tail.iter()
                    .map(|t| ui::dim(&format!("{bar}{}", cut(t, fit)))),
            );
        }
        out
    }

    fn clock(&self, d: Duration) -> String {
        if self.look.reduced_motion {
            // Between two frames 10 s apart any other value would be wrong anyway.
            return took(Duration::from_secs(d.as_secs() / 10 * 10));
        }
        took(d)
    }

    /// What is above the question and the box.
    fn work(&self, w: usize, room: Room) -> Vec<String> {
        let spin = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let spin = if self.look.reduced_motion {
            "●"
        } else {
            spin[self.ticks % spin.len()]
        };
        // The team's agents that are not at work, and why.
        let mut team: Vec<&str> = self.board.iter().filter_map(|e| e.to.as_deref()).collect();
        team.sort_unstable();
        team.dedup();
        team.retain(|a| !self.live.contains_key(*a));
        let names = self
            .live
            .keys()
            .map(|a| a.width())
            .chain(team.iter().map(|a| a.width()))
            .max()
            .unwrap_or(0);
        let mut out = vec![];
        for (a, l) in &self.live {
            let pad = " ".repeat(names - a.width());
            out.extend(self.agent(a, l, &pad, spin, w, room));
        }
        if self.busy {
            for a in &team {
                let pad = " ".repeat(names - a.width());
                let head = cut(&format!(" ◦ {a}{pad}  Waiting"), w);
                let why = format!(" · {}", self.waits(a));
                out.push(format!(
                    "{}{}",
                    super::tint(a, &head),
                    ui::dim(&cut(&why, w.saturating_sub(head.width())))
                ));
            }
            if self.live.is_empty() {
                out.push(ui::dim(&format!(" {spin} Starting")));
            }
        }
        let mut all: Vec<String> = self.tasks.clone();
        if self.open_tasks {
            for (a, l) in self.live.iter().filter(|(_, l)| !l.plan.is_empty()) {
                all.push(super::tint(a, &format!("Plan of {a}")));
                all.extend(l.plan.iter().map(|i| {
                    let mark = match i.state {
                        PlanState::Done => "✓",
                        PlanState::Active => "▸",
                        PlanState::Pending => "☐",
                    };
                    format!("  {mark} {}", i.text.replace('\n', " "))
                }));
            }
        }
        if self.open_tasks && room.tasks > 1 && !all.is_empty() {
            let more = all.len().saturating_sub(room.tasks);
            let shown = room.tasks - usize::from(more > 0);
            out.extend(all.iter().take(shown).map(|l| clip(l, w)));
            if more > 0 {
                out.push(ui::dim(&cut(&format!("  … {} more: /tasks", more + 1), w)));
            }
        } else if !self.board.is_empty() && room.tasks > 0 {
            out.push(ui::dim(&cut(&self.tasks_line(), w)));
        }
        out
    }

    /// Rows of the panel, and the cursor's row and column.
    fn panel(&self, cols: usize, rows: usize) -> (Vec<String>, usize, usize) {
        let w = cols.saturating_sub(1).max(16);
        let mut low = vec![];
        for (i, m) in self.queue.iter().enumerate().take(3) {
            let more = self.queue.len().saturating_sub(3);
            let hint = match i {
                2 if more > 0 => format!("  and {more} more"),
                _ if i + 1 == self.queue.len() => "  ↑ changes it".into(),
                _ => String::new(),
            };
            let m = cut(
                &format!(" ⏎ waits: {}", m.replace('\n', " ")),
                w.saturating_sub(hint.width()),
            );
            low.push(format!("{m}{}", ui::dim(&cut(&hint, w - m.width()))));
        }
        if !self.pinned.is_empty() {
            low.push(ui::yellow(&cut(&format!(" ? {}", self.pinned), w)));
            for (i, (key, means)) in self.answers.iter().enumerate() {
                let on = i == self.answer && self.editor.text.is_empty();
                let mark = if on { "❯" } else { " " };
                let l = cut(&format!("   {mark} {key:<4} {means}"), w);
                low.push(if on { ui::bold_cyan(&l) } else { ui::dim(&l) });
            }
        }
        let edge = |s: &str| {
            if self.pinned.is_empty() {
                ui::dim(s)
            } else {
                ui::yellow(s)
            }
        };
        let title = cut(&format!(" {} ", self.title), w - 6);
        let rest = "─".repeat(w - 3 - title.width());
        low.push(format!(
            "{}{}{}",
            edge("╭─"),
            ui::bold(&title),
            edge(&format!("{rest}╮"))
        ));
        let first = low.len();
        let inner = w - 6;
        let (text, row, col) = self.editor.layout(inner);
        // A long text scrolls inside the box.
        let room = (rows / 3).max(1);
        let from = (row + 1).saturating_sub(room);
        for (i, l) in text.iter().enumerate().skip(from).take(room) {
            let mark = if i == 0 {
                ui::bold_cyan("›")
            } else {
                " ".into()
            };
            let (shown, wide) = if self.editor.text.is_empty() {
                let hint = if !self.pinned.is_empty() {
                    "arrows and Enter to answer, or type a letter"
                } else if self.busy {
                    "write to them while they work"
                } else {
                    "what do you want done?  / commands  @ files"
                };
                let hint = cut(hint, inner);
                (ui::dim(&hint), hint.width())
            } else {
                (l.clone(), l.width())
            };
            let pad = " ".repeat(inner.saturating_sub(wide));
            low.push(format!("{} {mark} {shown}{pad} {}", edge("│"), edge("│")));
        }
        low.push(edge(&format!("╰{}╯", "─".repeat(w - 2))));
        let found = self.editor.hints();
        if self.editor.help {
            low.extend(shortcuts(w, (rows / 3).max(2)));
        } else if let Some(s) = &self.editor.search {
            let n = self.editor.matches(&s.query).len();
            let what = match n {
                _ if s.query.is_empty() => "type a part of it".into(),
                0 => "nothing like it".into(),
                n => format!("{} of {n}", s.nth + 1),
            };
            low.push(cut(
                &format!(
                    "  search: {}▏ {what} · ctrl+r older · enter takes it · esc",
                    s.query
                ),
                w,
            ));
        } else if found.is_empty() {
            // As Claude Code's: the keys on the left, the state on the right.
            let keys = if self.busy {
                "  esc to interrupt · ctrl+o steps"
            } else {
                "  ? for shortcuts"
            };
            let gap = w.saturating_sub(keys.width() + self.status.width());
            let line = if self.status.is_empty() {
                keys.into()
            } else if gap >= 2 {
                format!("{keys}{}{}", " ".repeat(gap), self.status)
            } else {
                format!("  {} · {}", self.status, keys.trim_start())
            };
            low.push(ui::dim(&cut(&line, w)));
        }
        let pick = self.editor.pick.min(found.len().saturating_sub(1));
        let top = (pick + 1).saturating_sub(MENU);
        let names = found.iter().map(|h| h.insert.width()).max().unwrap_or(0);
        if self.editor.search.is_none() {
            for (i, h) in found.iter().enumerate().skip(top).take(MENU) {
                let l = cut(&format!("  {:<names$} {}", h.insert, h.about), w);
                low.push(if i == pick {
                    ui::bold_cyan(&l)
                } else {
                    ui::dim(&l)
                });
            }
        }
        // The box and a question come first; the work has what is left, and of a tall
        // terminal no more than two thirds, so that the conversation stays in sight.
        let free = rows.saturating_sub(1 + low.len());
        let most = free.min((rows * 2 / 3).saturating_sub(low.len()).max(4));
        let mut room = Room {
            tail: if self.details { 6 } else { 2 },
            steps: if self.details { 8 } else { 3 },
            tasks: if self.open_tasks { rows } else { 1 },
            words: 3,
        };
        let mut out = self.work(w, room);
        while out.len() > most && room.cut() {
            out = self.work(w, room);
        }
        out.truncate(free);
        let mut at = out.len() + first + row - from;
        out.append(&mut low);
        // Taller than the terminal, it could not be drawn over again.
        let over = (out.len() + 1).saturating_sub(rows).min(at - 1);
        out.drain(..over);
        at -= over;
        (out, at, col + 4)
    }

    /// Time until the panel has to be drawn without anything new; `None`: never.
    pub fn wait(&self) -> Option<Duration> {
        if self.dirty {
            return Some(FRAME.saturating_sub(self.drawn.elapsed()));
        }
        let every = Duration::from_secs(if self.look.reduced_motion { 10 } else { 1 });
        (self.busy || !self.live.is_empty()).then(|| every.saturating_sub(self.drawn.elapsed()))
    }

    /// Nothing came for as long as `wait` said.
    pub fn tick(&mut self) -> Result<()> {
        if !self.dirty {
            self.ticks += 1;
        }
        self.draw()
    }

    /// Something changed: shown at once, or with what else comes within a frame's time.
    pub fn changed(&mut self, now: bool) -> Result<()> {
        self.dirty = true;
        if now || self.drawn.elapsed() >= FRAME {
            return self.draw();
        }
        Ok(())
    }

    /// The whole panel again, whatever is on the screen.
    pub fn redraw(&mut self) {
        self.out.distrust();
    }

    fn draw(&mut self) -> Result<()> {
        let (cols, rows) = terminal::size().unwrap_or((80, 24));
        let (lines, row, col) = self.panel(cols as usize, rows as usize);
        self.write(lines, (row, col))
    }

    fn write(&mut self, lines: Vec<String>, at: (usize, usize)) -> Result<()> {
        let (cols, rows) = terminal::size().unwrap_or((80, 24));
        let bytes = (self.out).frame(&out::take(), lines, at, (cols as usize, rows as usize));
        (self.drawn, self.dirty) = (Instant::now(), false);
        if bytes.is_empty() {
            return Ok(());
        }
        let mut o = std::io::stdout().lock();
        o.write_all(&bytes)?;
        o.flush()?;
        Ok(())
    }

    /// `None`: nothing to do for the chat but to redraw.
    pub fn on(&mut self, ev: Event) -> Option<Act> {
        match ev {
            Event::Key(k)
                if k.kind != KeyEventKind::Release
                    && !self.answers.is_empty()
                    && self.editor.text.is_empty()
                    && matches!(k.code, KeyCode::Up | KeyCode::Down | KeyCode::Enter) =>
            {
                let last = self.answers.len() - 1;
                match k.code {
                    KeyCode::Up => self.answer = self.answer.saturating_sub(1),
                    KeyCode::Down => self.answer = (self.answer + 1).min(last),
                    // An Enter meant for something else doesn't agree to anything.
                    _ if self.asked.elapsed() < Duration::from_millis(700) => {}
                    _ => return Some(Act::Send(self.answers[self.answer].0.into())),
                }
                None
            }
            Event::Key(k) if k.kind != KeyEventKind::Release => {
                Some(self.editor.key(k)).filter(|a| *a != Act::Edited)
            }
            Event::Paste(s) => {
                self.editor.paste(&s);
                None
            }
            // Some terminals end up at the same size with other contents.
            Event::Resize(..) => {
                self.out.distrust();
                None
            }
            _ => None,
        }
    }
}

/// The keys of the box, shown on `?` as Claude Code does: two columns where they fit.
fn shortcuts(w: usize, rows: usize) -> Vec<String> {
    const KEYS: [(&str, &str); 16] = [
        ("enter", "send"),
        ("shift+enter", "new line"),
        ("/", "commands"),
        ("@", "a file"),
        ("codex, …", "talk to one agent"),
        ("tab", "complete"),
        ("↑ ↓", "what you sent before, or what waits"),
        ("ctrl+r", "search what you sent"),
        ("esc", "interrupt them"),
        ("ctrl+o", "every step, or results only"),
        ("ctrl+t", "all tasks and plans"),
        ("ctrl+g", "write in your editor"),
        ("ctrl+u", "clear what is written"),
        ("ctrl+l", "draw the screen again"),
        ("ctrl+d", "leave"),
        ("?", "hide this"),
    ];
    let key = KEYS.iter().map(|(k, _)| k.width()).max().unwrap_or(0);
    let cell = |(k, m): &(&str, &str)| format!("  {}{}  {m}", k, " ".repeat(key - k.width()));
    let half = KEYS.len().div_ceil(2);
    let wide = KEYS.iter().map(|k| cell(k).width()).max().unwrap_or(0) + 2;
    let lines: Vec<String> = if w >= wide * 2 && rows >= half {
        (0..half)
            .map(|i| {
                let l = cell(&KEYS[i]);
                let r = KEYS.get(i + half).map(cell).unwrap_or_default();
                format!("{l}{}{r}", " ".repeat(wide - l.width()))
            })
            .collect()
    } else {
        KEYS.iter().map(cell).collect()
    };
    lines
        .iter()
        .take(rows)
        .map(|l| ui::dim(&cut(l, w)))
        .collect()
}

/// At most `width` columns of a line with color codes.
fn clip(l: &str, width: usize) -> String {
    if visible(l) <= width {
        return l.into();
    }
    let (mut out, mut n, mut code) = (String::new(), 0, false);
    for c in l.chars() {
        match c {
            '\x1b' => code = true,
            'm' if code => code = false,
            _ if code => {}
            c => {
                n += c.width().unwrap_or(0);
                if n > width {
                    break;
                }
            }
        }
        out.push(c);
    }
    out + "\x1b[0m"
}

impl Drop for Screen {
    fn drop(&mut self) {
        // What was said and not shown yet goes out with the panel's removal.
        let said = out::release();
        let size = terminal::size().unwrap_or((80, 24));
        let size = (size.0 as usize, size.1 as usize);
        let bytes = self.out.frame(&said, vec![], (0, 0), size);
        let mut o = std::io::stdout().lock();
        let _ = o.write_all(&bytes);
        restore(&mut o);
    }
}

const RESTORE: &str = "\x1b[?2026l\x1b[?25h\x1b[?2004l";

/// The terminal as it was: whatever a frame cut short left on, and line input.
fn restore(o: &mut impl Write) {
    let _ = o.write_all(RESTORE.as_bytes());
    let _ = o.flush();
    let _ = terminal::disable_raw_mode();
}

/// Stopped from outside, rma leaves a terminal that can be used.
#[cfg(unix)]
fn restore_when_stopped() {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Ok(mut signals) =
            signal_hook::iterator::Signals::new([SIGHUP, SIGINT, SIGQUIT, SIGTERM])
        else {
            return;
        };
        std::thread::spawn(move || {
            if let Some(s) = signals.forever().next() {
                // Not through the lock: whoever holds it may be stuck writing.
                let _ = rustix::io::write(std::io::stdout(), format!("{RESTORE}\r\n").as_bytes());
                let _ = terminal::disable_raw_mode();
                let _ = signal_hook::low_level::emulate_default_handler(s);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rma_collab::activity::Tool;

    fn press(e: &mut Editor, code: KeyCode, m: KeyModifiers) -> Act {
        e.key(KeyEvent::new(code, m))
    }

    fn typed(s: &str) -> Editor {
        let mut e = Editor::default();
        for c in s.chars() {
            press(&mut e, KeyCode::Char(c), KeyModifiers::NONE);
        }
        e
    }

    #[test]
    fn editing_respects_accents_and_words() {
        let mut e = typed("não é só");
        press(&mut e, KeyCode::Left, KeyModifiers::NONE);
        press(&mut e, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(e.text, "não é ó");
        press(&mut e, KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(e.text, "não ó");
        press(&mut e, KeyCode::Home, KeyModifiers::NONE);
        press(&mut e, KeyCode::Right, KeyModifiers::CONTROL);
        press(&mut e, KeyCode::Char('k'), KeyModifiers::CONTROL);
        assert_eq!(e.text, "não");
    }

    #[test]
    fn enter_sends_and_a_paste_stays_one_message() {
        let mut e = Editor::default();
        e.paste("a\r\nb\x1b[2J");
        press(&mut e, KeyCode::Enter, KeyModifiers::ALT);
        press(&mut e, KeyCode::Char('c'), KeyModifiers::NONE);
        let sent = press(&mut e, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(sent, Act::Send("a\nb[2J\nc".into()));
        assert!(e.text.is_empty());
        // Empty: nothing to send, and Ctrl+C is for the agents.
        assert_eq!(
            press(&mut e, KeyCode::Enter, KeyModifiers::NONE),
            Act::Edited
        );
        assert_eq!(
            press(&mut e, KeyCode::Char('c'), KeyModifiers::CONTROL),
            Act::Interrupt
        );
    }

    #[test]
    fn history_keeps_the_unsent_text() {
        let mut e = typed("one");
        press(&mut e, KeyCode::Enter, KeyModifiers::NONE);
        e.paste("half");
        press(&mut e, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(e.text, "one");
        press(&mut e, KeyCode::Up, KeyModifiers::NONE);
        press(&mut e, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(e.text, "half");
    }

    #[test]
    fn commands_are_offered_and_chosen() {
        let mut e = typed("/te");
        assert_eq!(e.hints()[0].insert, "/team ");
        // Enter completes an unfinished command instead of sending it.
        let k = press(&mut e, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!((k, e.text.as_str()), (Act::Edited, "/team "));
        assert!(e.hints().is_empty());
        let mut e = typed("/p");
        press(&mut e, KeyCode::Down, KeyModifiers::NONE);
        let second = e.hints()[1].insert.clone();
        press(&mut e, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(e.text, second);
        let mut e = typed("/tasks");
        let sent = press(&mut e, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(sent, Act::Send("/tasks".into()));
        // Every command of the help can be reached.
        for c in ["/stop", "/resume", "/decide", "/quit", "/diff"] {
            assert!(typed(c).hints().iter().any(|h| h.insert.trim() == c), "{c}");
        }
    }

    #[test]
    fn files_are_completed_where_the_cursor_is() {
        let mut e = Editor {
            files: Some(vec!["src/chat/screen.rs".into(), "docs/a screen.md".into()]),
            ..Editor::default()
        };
        e.paste("fix é @scr");
        assert_eq!(e.hints().len(), 2);
        press(&mut e, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(e.text, "fix é @src/chat/screen.rs ");
        // `@` never holds a message back.
        e.paste("@scr");
        assert!(matches!(
            press(&mut e, KeyCode::Enter, KeyModifiers::NONE),
            Act::Send(_)
        ));
    }

    #[test]
    fn question_mark_lists_the_keys() {
        let mut e = Editor::default();
        let key = |c| KeyEvent::new(c, KeyModifiers::NONE);
        e.key(key(KeyCode::Char('?')));
        assert!(e.help && e.text.is_empty());
        e.key(key(KeyCode::Char('?')));
        assert!(!e.help);
        e.key(key(KeyCode::Char('?')));
        e.key(key(KeyCode::Char('a')));
        assert!(!e.help);
        // Inside a text it is only a question mark.
        e.key(key(KeyCode::Char('?')));
        assert_eq!(e.text, "a?");
        for (w, rows) in [(20, 2), (80, 8), (200, 20)] {
            let l = shortcuts(w, rows);
            assert!(l.len() <= rows && l.iter().all(|l| visible(l) <= w), "{w}");
        }
        assert_eq!(shortcuts(200, 20).len(), 8);
    }

    #[test]
    fn long_text_wraps_and_the_cursor_follows() {
        let e = typed("abcdef");
        assert_eq!(
            e.layout(3),
            (vec!["abc".into(), "def".into(), String::new()], 2, 0)
        );
        let e = typed("日本語");
        assert_eq!(e.layout(5), (vec!["日本".into(), "語".into()], 1, 2));
    }

    #[test]
    fn what_was_sent_is_found_again() {
        let mut e = typed("");
        for t in ["fix the parser", "run the tests", "fix the lexer"] {
            e.history.push(t.into());
        }
        e.paste("half");
        press(&mut e, KeyCode::Char('r'), KeyModifiers::CONTROL);
        for c in "fix".chars() {
            press(&mut e, KeyCode::Char(c), KeyModifiers::NONE);
        }
        assert_eq!(e.text, "fix the lexer");
        press(&mut e, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert_eq!(e.text, "fix the parser");
        // Enter takes it into the box; it isn't sent yet.
        let k = press(&mut e, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!((k, e.text.as_str()), (Act::Edited, "fix the parser"));
        assert!(e.search.is_none());
        press(&mut e, KeyCode::Char('r'), KeyModifiers::CONTROL);
        press(&mut e, KeyCode::Char('t'), KeyModifiers::NONE);
        press(&mut e, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(e.text, "fix the parser");
    }

    #[test]
    fn arrow_up_takes_back_what_waits() {
        let mut e = typed("sent");
        press(&mut e, KeyCode::Enter, KeyModifiers::NONE);
        e.queued = true;
        assert_eq!(press(&mut e, KeyCode::Up, KeyModifiers::NONE), Act::Unqueue);
        e.queued = false;
        press(&mut e, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(e.text, "sent");
    }

    fn started(s: &mut Screen, id: &str, tool: Tool, target: &str) {
        let a = Activity::ToolStarted {
            id: id.into(),
            parent: None,
            tool,
            target: target.into(),
        };
        s.activity("claude", &a, true);
    }

    #[test]
    fn the_panel_fits_any_terminal() {
        let mut s = Screen::new(&"t".repeat(90), typed(&"x".repeat(500)), Look::default());
        s.status = "s".repeat(300);
        s.busy = true;
        s.pin(
            "q".repeat(300),
            vec![("y", "z".repeat(300)), ("n", "no".into())],
        );
        s.tasks = vec![format!("\x1b[2m{}\x1b[0m", "t".repeat(300)); 30];
        s.open_tasks = true;
        s.queued(vec!["w".repeat(300); 5]);
        s.started("claude");
        started(&mut s, "1", Tool::Run, &"y".repeat(300));
        let text = Activity::Text {
            tail: "日本 ".repeat(200),
        };
        s.activity("claude", &text, true);
        s.activity(
            "claude",
            &Activity::Context {
                used: 38,
                window: Some(100),
            },
            true,
        );
        for (cols, rows) in [(20, 6), (20, 12), (80, 24), (200, 50)] {
            let (lines, row, col) = s.panel(cols, rows);
            assert!(lines.iter().all(|l| visible(l) < cols), "{cols}");
            assert!(row < lines.len() && col < cols);
            assert!(lines.len() < rows.max(8), "{} of {rows}", lines.len());
            assert!(lines[row].contains('x'), "the box is there");
            if rows >= 20 {
                assert!(lines.iter().any(|l| l.contains("? qqq")), "{rows}");
            }
        }
        s.step("claude", "works on c1", &["c1".into()]);
        started(&mut s, "2", Tool::Read, "lib/theme.dart");
        for (cols, rows) in [(20, 6), (80, 24), (200, 50)] {
            let (lines, _, _) = s.panel(cols, rows);
            assert!(lines.iter().all(|l| visible(l) < cols), "{cols}");
        }
        assert!(s.panel(200, 60).0[0].contains("context 38%"));
        assert_eq!(s.working_ids(), ["c1"]);
        assert_eq!(s.finished("claude"), "1 read, 1 command");
        assert!(s.working_ids().is_empty());
        // The arrows choose an answer only while nothing is being written, and an Enter
        // that was on its way doesn't choose.
        let key = |c| Event::Key(KeyEvent::new(c, KeyModifiers::NONE));
        s.editor = Editor::default();
        s.asked = Instant::now();
        assert_eq!(s.on(key(KeyCode::Enter)), None);
        s.asked = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        s.on(key(KeyCode::Down));
        assert_eq!(s.on(key(KeyCode::Enter)), Some(Act::Send("n".into())));
        s.on(key(KeyCode::Char('x')));
        assert_eq!(s.on(key(KeyCode::Enter)), Some(Act::Send("x".into())));
        // Nothing drawn by these tests.
        std::mem::forget(s);
    }

    #[test]
    fn a_small_terminal_loses_output_then_steps_then_tasks() {
        let mut s = Screen::new("rma chat", Editor::default(), Look::default());
        s.busy = true;
        s.started("claude");
        for i in 0..4 {
            started(&mut s, &i.to_string(), Tool::Run, &format!("cmd{i}"));
        }
        s.tasks = vec!["task".into(); 3];
        s.open_tasks = true;
        let has = |rows: usize, what: &str| s.panel(80, rows).0.iter().any(|l| l.contains(what));
        assert!(has(40, "▸ Running cmd1") && has(40, "task"));
        assert!(!has(12, "▸ Running cmd1") && has(12, "task"));
        // At the least, who works and on what.
        assert!(has(6, "claude  Running cmd3") && !has(6, "task"));
        // Nothing moves on its own when nobody works.
        s.idle();
        s.dirty = false;
        assert!(s.wait().is_none());
        std::mem::forget(s);
    }
}
