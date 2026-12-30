//! The bottom of the terminal during a chat: what each agent is doing, and a box to write
//! in that stays there while they work. Everything else scrolls above it.

use crate::ui;
use anyhow::Result;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::{cursor, event, execute, queue, terminal};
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
            KeyCode::Up => self.recall(self.back + 1),
            KeyCode::Down if self.back > 0 => self.recall(self.back - 1),
            KeyCode::Char('o') if ctrl => return Act::Details,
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

/// An agent at work.
struct Live {
    since: Instant,
    /// The last steps, in plain words, and when each began.
    recent: Vec<(String, Instant)>,
    /// Reads, edits, commands, others.
    did: [usize; 4],
}

pub fn took(d: Duration) -> String {
    match d.as_secs() {
        s @ 0..60 => format!("{s}s"),
        s => format!("{}m{:02}s", s / 60, s % 60),
    }
}

fn plural(n: usize, one: &str) -> Option<String> {
    (n > 0).then(|| format!("{n} {one}{}", if n == 1 { "" } else { "s" }))
}

impl Live {
    fn act(&mut self, text: &str) {
        let i = match text.split_whitespace().next().unwrap_or("") {
            "Read" | "Grep" | "Glob" => 0,
            "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => 1,
            "Bash" | "Run" => 2,
            _ => 3,
        };
        self.did[i] += 1;
        if self.recent.len() >= STEPS {
            self.recent.remove(0);
        }
        self.recent.push((plain(text), Instant::now()));
    }

    fn summary(&self) -> String {
        let [r, e, c, _] = self.did;
        [plural(r, "read"), plural(e, "edit"), plural(c, "command")]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Steps of each agent at work kept on the screen.
const STEPS: usize = 3;

/// A step as the user would say it: "reads lib/a.dart", "runs flutter analyze".
fn plain(text: &str) -> String {
    let (verb, what) = text.split_once(' ').unwrap_or((text, ""));
    let what = what.trim();
    let file = |w: &str| w.trim_start_matches("./").to_string();
    match verb {
        "Read" => format!("reads {}", file(what)),
        "Write" => format!("writes {}", file(what)),
        "Edit" | "MultiEdit" | "NotebookEdit" => format!("edits {}", file(what)),
        "Grep" | "Glob" | "Search" => format!("searches {what}"),
        "Bash" | "Run" => format!("runs {}", command_words(what)),
        "WebFetch" | "WebSearch" => format!("looks up {what}"),
        "Task" | "Agent" => format!("hands off: {what}"),
        "TodoWrite" => "updates its to-do list".into(),
        "" | "thinking" => "thinks".into(),
        v if v.chars().next().is_some_and(char::is_uppercase) => {
            format!("uses {v} {what}").trim_end().into()
        }
        // Codex says what it thinks in words.
        _ => format!("thinks: {text}"),
    }
}

/// The programs a command runs, with their first argument: no `cd`, no shell wrapper.
fn command_words(cmd: &str) -> String {
    let mut cmd = cmd.trim();
    for wrap in [
        "/bin/bash -lc ",
        "bash -lc ",
        "/bin/sh -c ",
        "sh -c ",
        "zsh -lc ",
    ] {
        if let Some(rest) = cmd.strip_prefix(wrap) {
            cmd = rest.trim_matches(['"', '\'']);
        }
    }
    // Words of each program in the line; quoted text stays one word.
    let mut segs: Vec<Vec<String>> = vec![vec![]];
    let (mut word, mut quote, mut to_file) = (String::new(), None, false);
    let flush = |word: &mut String, segs: &mut Vec<Vec<String>>, to_file: &mut bool| {
        if !word.is_empty() {
            if !std::mem::take(to_file) {
                if let Some(s) = segs.last_mut() {
                    s.push(std::mem::take(word));
                }
            }
            word.clear();
        }
    };
    for c in cmd.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.push(c),
            None => match c {
                '\'' | '"' => quote = Some(c),
                '|' | ';' | '&' | '\n' | '(' | ')' => {
                    flush(&mut word, &mut segs, &mut to_file);
                    if segs.last().is_some_and(|s| !s.is_empty()) {
                        segs.push(vec![]);
                    }
                }
                // What follows a redirection is a file; `2>` names a stream.
                '>' | '<' => {
                    if word.chars().all(|c| c.is_ascii_digit()) {
                        word.clear();
                    }
                    flush(&mut word, &mut segs, &mut to_file);
                    to_file = true;
                }
                c if c.is_whitespace() => flush(&mut word, &mut segs, &mut to_file),
                c => word.push(c),
            },
        }
    }
    flush(&mut word, &mut segs, &mut to_file);
    let parts: Vec<String> = segs
        .iter()
        .filter_map(|words| {
            let (prog, args) = words.split_first()?;
            if matches!(prog.as_str(), "cd" | "echo" | "true" | "set" | "export") {
                return None;
            }
            let prog = prog.rsplit('/').next().unwrap_or(prog);
            let arg = args
                .iter()
                .find(|a| !a.starts_with('-') && !a.is_empty() && a.len() <= 30);
            Some(match arg {
                Some(a) => format!("{prog} {a}"),
                None => prog.to_string(),
            })
        })
        .collect();
    let mut shown: Vec<String> = vec![];
    for p in parts {
        if !shown.contains(&p) {
            shown.push(p);
        }
    }
    match shown.len() {
        0 => cmd.split_whitespace().next().unwrap_or("a command").into(),
        1..=3 => shown.join(", "),
        n => format!("{} and {} more", shown[..3].join(", "), n - 3),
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

pub struct Screen {
    pub editor: Editor,
    live: BTreeMap<String, Live>,
    /// Mode, round and tokens; read from disk, so not on every redraw.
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
    /// The team's tasks as they were last sent.
    pub board: Vec<Entry>,
    /// The team turn each agent is in: what it does, and the tasks it is about.
    working: BTreeMap<String, (String, Vec<String>)>,
    /// Name on the box.
    title: String,
    opened: Instant,
    /// Width of each row on the screen now, and the row the cursor is in.
    drawn: Vec<usize>,
    row: usize,
}

impl Screen {
    /// `None` where only plain lines work (pipes, dumb terminals).
    pub fn open(
        title: &str,
        agents: Vec<String>,
        project: Option<PathBuf>,
        history: Vec<String>,
    ) -> Result<Option<Screen>> {
        let dumb = std::env::var_os("TERM").is_some_and(|t| t == "dumb");
        if !std::io::stdin().is_terminal()
            || !std::io::stdout().is_terminal()
            || dumb
            || (cfg!(windows) && !ui::enabled())
        {
            return Ok(None);
        }
        terminal::enable_raw_mode()?;
        let s = Screen {
            editor: Editor {
                agents,
                project,
                history,
                ..Editor::default()
            },
            live: BTreeMap::new(),
            status: String::new(),
            busy: false,
            details: false,
            pinned: String::new(),
            answers: vec![],
            answer: 0,
            asked: Instant::now(),
            tasks: vec![],
            board: vec![],
            working: BTreeMap::new(),
            title: title.into(),
            opened: Instant::now(),
            drawn: vec![],
            row: 0,
        };
        // Raw input, but "\n" still starts a new line: the rest of the program just prints.
        #[cfg(unix)]
        {
            use rustix::termios::{tcgetattr, tcsetattr, OptionalActions, OutputModes};
            let out = std::io::stdin();
            let mut t = tcgetattr(&out)?;
            t.output_modes |= OutputModes::OPOST | OutputModes::ONLCR;
            tcsetattr(&out, OptionalActions::Now, &t)?;
        }
        execute!(std::io::stdout(), event::EnableBracketedPaste)?;
        Ok(Some(s))
    }

    /// What is in the box, not sent yet.
    pub fn typed(&self) -> &str {
        &self.editor.text
    }

    /// Put back what was in the box when the terminal closed.
    pub fn retype(&mut self, text: &str) {
        self.editor.text = text.into();
        self.editor.cur = self.editor.text.len();
    }

    pub fn started(&mut self, agent: &str) {
        let l = Live {
            since: Instant::now(),
            recent: vec![],
            did: [0; 4],
        };
        self.live.insert(agent.into(), l);
    }

    pub fn activity(&mut self, agent: &str, text: &str) {
        if let Some(l) = self.live.get_mut(agent) {
            l.act(text);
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
            return "waiting: no task of its own left, it reviews and checks what is done".into();
        };
        let first = self
            .board
            .iter()
            .take_while(|e| e.id != mine.id)
            .find_map(|e| busy.iter().find(|(i, _)| **i == e.id));
        match first {
            Some((i, a)) => format!("waiting: {} comes after {i}, which {a} is on", mine.id),
            None => format!("waiting: {} is next", mine.id),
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

    /// Take the panel away, to print above it.
    pub fn hide(&mut self) -> Result<()> {
        if self.drawn.is_empty() {
            return Ok(());
        }
        let mut o = std::io::stdout().lock();
        // The terminal may have become narrower and wrapped what was there.
        let cols = terminal::size().map_or(80, |(c, _)| c.max(1) as usize);
        let up: usize = self.drawn[..self.row]
            .iter()
            .map(|w| w.div_ceil(cols).max(1))
            .sum();
        queue!(o, terminal::BeginSynchronizedUpdate)?;
        if up > 0 {
            queue!(o, cursor::MoveUp(up.min(u16::MAX as usize) as u16))?;
        }
        queue!(
            o,
            cursor::MoveToColumn(0),
            terminal::Clear(terminal::ClearType::FromCursorDown)
        )?;
        o.flush()?;
        self.drawn.clear();
        Ok(())
    }

    /// Rows of the panel, and the cursor's row and column.
    fn panel(&self, cols: usize, rows: usize) -> (Vec<String>, usize, usize) {
        let w = cols.saturating_sub(1).max(16);
        let mut out = vec![];
        let spin = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let spin = spin[(self.opened.elapsed().as_millis() / 250) as usize % spin.len()];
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
        // Room for the agents, a question and the box comes first.
        let space = rows.saturating_sub(16).min(8);
        if space >= 2 && !self.tasks.is_empty() {
            let more = self.tasks.len().saturating_sub(space);
            let shown = space - usize::from(more > 0);
            out.extend(self.tasks.iter().take(shown).map(|l| clip(l, w)));
            if more > 0 {
                out.push(ui::dim(&format!("  … {} more: /tasks", more + 1)));
            }
        }
        // Under each agent its last steps, as far as the terminal allows.
        let steps = match rows {
            0..20 => 0,
            20..30 => 1,
            _ => STEPS,
        };
        for (a, l) in &self.live {
            let pad = " ".repeat(names - a.width());
            let mut info = vec![];
            if let Some((what, _)) = self.working.get(a) {
                info.push(what.clone());
            }
            info.push(took(l.since.elapsed()));
            let done = l.summary();
            if !done.is_empty() {
                info.push(done);
            }
            if steps == 0 {
                let now = l.recent.last().map_or("thinks", |(t, _)| t.as_str());
                info.push(now.into());
            }
            let head = format!(" {spin} {a}{pad}  ");
            let info = cut(&info.join(" · "), w.saturating_sub(head.width()));
            out.push(format!(
                "{}{}",
                super::tint(a, &cut(&head, w)),
                ui::dim(&info)
            ));
            let shown = l.recent.len().saturating_sub(steps);
            let indent = " ".repeat(names + 4);
            for (i, (t, at)) in l.recent.iter().enumerate().skip(shown) {
                let current = i + 1 == l.recent.len();
                let mark = if current { "›" } else { "✓" };
                let wait = at.elapsed();
                let age = if current && wait >= Duration::from_secs(10) {
                    format!("  {}", took(wait))
                } else {
                    String::new()
                };
                let room = w.saturating_sub(indent.width() + 2 + age.width());
                let line = format!("{indent}{mark} {}", cut(t, room));
                out.push(if current {
                    format!("{line}{}", ui::dim(&age))
                } else {
                    ui::dim(&line)
                });
            }
            if steps > 0 && l.recent.is_empty() {
                out.push(ui::dim(&format!("{indent}› thinks")));
            }
        }
        if self.busy {
            for a in &team {
                let pad = " ".repeat(names - a.width());
                let head = format!(" · {a}{pad}  ");
                out.push(format!(
                    "{}{}",
                    super::tint(a, &cut(&head, w)),
                    ui::dim(&cut(&self.waits(a), w.saturating_sub(head.width())))
                ));
            }
        }
        if self.busy && self.live.is_empty() {
            out.push(ui::dim(&format!(" {spin} starting")));
        }
        if !self.pinned.is_empty() {
            out.push(ui::yellow(&cut(&format!(" ? {}", self.pinned), w)));
            for (i, (key, means)) in self.answers.iter().enumerate() {
                let on = i == self.answer && self.editor.text.is_empty();
                let mark = if on { "❯" } else { " " };
                let l = cut(&format!("   {mark} {key:<4} {means}"), w);
                out.push(if on { ui::bold_cyan(&l) } else { ui::dim(&l) });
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
        out.push(format!(
            "{}{}{}",
            edge("╭─"),
            ui::bold(&title),
            edge(&format!("{rest}╮"))
        ));
        let first = out.len();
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
            out.push(format!("{} {mark} {shown}{pad} {}", edge("│"), edge("│")));
        }
        out.push(edge(&format!("╰{}╯", "─".repeat(w - 2))));
        let found = self.editor.hints();
        if found.is_empty() {
            let keys = if self.busy {
                "Ctrl+C stop · Ctrl+O details"
            } else {
                "/help · Ctrl+D leave"
            };
            let line = if self.status.is_empty() {
                format!("  {keys}")
            } else {
                format!("  {} · {keys}", self.status)
            };
            out.push(ui::dim(&cut(&line, w)));
        }
        let pick = self.editor.pick.min(found.len().saturating_sub(1));
        let top = (pick + 1).saturating_sub(MENU);
        let names = found.iter().map(|h| h.insert.width()).max().unwrap_or(0);
        for (i, h) in found.iter().enumerate().skip(top).take(MENU) {
            let l = cut(&format!("  {:<names$} {}", h.insert, h.about), w);
            out.push(if i == pick {
                ui::bold_cyan(&l)
            } else {
                ui::dim(&l)
            });
        }
        let mut at = first + row - from;
        // Taller than the terminal, it could not be erased again.
        let over = (out.len() + 1).saturating_sub(rows).min(first - 1);
        out.drain(..over);
        at -= over;
        (out, at, col + 4)
    }

    pub fn draw(&mut self) -> Result<()> {
        self.hide()?;
        let (cols, rows) = terminal::size().unwrap_or((80, 24));
        let (lines, row, col) = self.panel(cols as usize, rows as usize);
        let mut o = std::io::stdout().lock();
        write!(o, "{}", lines.join("\n"))?;
        let up = lines.len() - 1 - row;
        if up > 0 {
            queue!(o, cursor::MoveUp(up as u16))?;
        }
        queue!(
            o,
            cursor::MoveToColumn(col as u16),
            terminal::EndSynchronizedUpdate
        )?;
        o.flush()?;
        self.drawn = lines.iter().map(|l| visible(l)).collect();
        self.row = row;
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
            _ => None,
        }
    }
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

/// Columns of a line without its color codes.
fn visible(l: &str) -> usize {
    let mut n = 0;
    let mut code = false;
    for c in l.chars() {
        match c {
            '\x1b' => code = true,
            'm' if code => code = false,
            _ if code => {}
            c => n += c.width().unwrap_or(0),
        }
    }
    n
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.hide();
        let _ = execute!(
            std::io::stdout(),
            terminal::EndSynchronizedUpdate,
            event::DisableBracketedPaste
        );
        let _ = terminal::disable_raw_mode();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn steps_read_as_plain_words() {
        use super::plain;
        assert_eq!(plain("Read lib/theme.dart"), "reads lib/theme.dart");
        assert_eq!(
            plain("Bash cd workstation; cat lib/theme.dart; (flutter analyze 2>&1 | tail -15)"),
            "runs cat lib/theme.dart, flutter analyze, tail"
        );
        assert_eq!(
            plain("Run /bin/bash -lc 'cd /x && rg -n foo lib | head -5'"),
            "runs rg foo, head"
        );
        assert_eq!(
            plain("Bash cat a.log | rg -o \"(Row|Column)\" 2>/dev/null | sort"),
            "runs cat a.log, rg (Row|Column), sort"
        );
        assert_eq!(plain("thinking"), "thinks");
        assert_eq!(plain("TodoWrite"), "updates its to-do list");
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
    fn the_panel_fits_any_terminal() {
        let mut s = Screen {
            editor: typed(&"x".repeat(500)),
            live: BTreeMap::new(),
            status: "s".repeat(300),
            busy: true,
            details: false,
            pinned: "q".repeat(300),
            answers: vec![("y", "z".repeat(300)), ("n", "no".into())],
            answer: 0,
            asked: Instant::now(),
            tasks: vec![format!("\x1b[2m{}\x1b[0m", "t".repeat(300)); 30],
            board: vec![],
            working: BTreeMap::new(),
            title: "t".repeat(90),
            opened: Instant::now(),
            drawn: vec![],
            row: 0,
        };
        s.started("claude");
        s.activity("claude", &format!("Bash {}", "y".repeat(300)));
        for (cols, rows) in [(20, 6), (80, 24), (200, 50)] {
            let (lines, row, col) = s.panel(cols, rows);
            assert!(lines.iter().all(|l| visible(l) < cols), "{cols}");
            assert!(row < lines.len() && col < cols);
            assert!(lines.len() < rows.max(8), "{} of {rows}", lines.len());
        }
        s.step("claude", "works on c1", &["c1".into()]);
        s.activity("claude", "Read lib/theme.dart");
        for (cols, rows) in [(20, 6), (80, 24), (200, 50)] {
            let (lines, _, _) = s.panel(cols, rows);
            assert!(lines.iter().all(|l| visible(l) < cols), "{cols}");
        }
        assert_eq!(s.working_ids(), ["c1"]);
        assert_eq!(s.finished("claude"), "1 read, 1 command");
        assert!(s.working_ids().is_empty());
        // The arrows choose an answer only while nothing is being written, and an Enter
        // that was on its way doesn't choose.
        let key = |c| Event::Key(KeyEvent::new(c, KeyModifiers::NONE));
        s.editor = Editor::default();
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
}
