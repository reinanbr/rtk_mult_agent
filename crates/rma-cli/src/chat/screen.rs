//! The bottom of the terminal during a chat: what each agent is doing, and a box to write
//! in that stays there while they work. Everything else scrolls above it.

use crate::ui;
use anyhow::Result;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::{cursor, event, execute, queue, terminal};
use rma_collab::command;
use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// What a key means to the chat.
#[derive(Debug, PartialEq)]
pub enum Act {
    Edited,
    Send(String),
    /// Ctrl+C with nothing written, or Esc.
    Interrupt,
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

    /// Commands that begin with what is written, as the help shows them.
    fn matching(&self) -> Vec<&'static str> {
        if !self.text.starts_with('/') || self.text.contains(char::is_whitespace) {
            return vec![];
        }
        command::HELP
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with(&self.text))
            .collect()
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
            KeyCode::Tab => {
                if let Some(first) = self.matching().first() {
                    self.text = first.split_whitespace().next().unwrap_or("").into();
                    self.text.push(' ');
                    self.cur = self.text.len();
                }
            }
            // AltGr arrives as Ctrl+Alt on Windows and writes characters.
            KeyCode::Char(c) if ctrl == alt => self.insert(c.encode_utf8(&mut [0; 4])),
            _ => {}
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
    last: String,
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
        self.last = text.into();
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

/// At most `width` columns of `s`.
fn cut(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.into();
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
    /// Width of each row on the screen now, and the row the cursor is in.
    drawn: Vec<usize>,
    row: usize,
}

impl Screen {
    /// `None` where only plain lines work (pipes, dumb terminals).
    pub fn open() -> Result<Option<Screen>> {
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
            editor: Editor::default(),
            live: BTreeMap::new(),
            status: String::new(),
            busy: false,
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

    pub fn started(&mut self, agent: &str) {
        let l = Live {
            since: Instant::now(),
            last: "thinking".into(),
            did: [0; 4],
        };
        self.live.insert(agent.into(), l);
    }

    pub fn activity(&mut self, agent: &str, text: &str) {
        if let Some(l) = self.live.get_mut(agent) {
            l.act(text);
        }
    }

    /// The agent's turn is over: what it did, in a few words.
    pub fn finished(&mut self, agent: &str) -> String {
        self.live
            .remove(agent)
            .map_or(String::new(), |l| l.summary())
    }

    pub fn idle(&mut self) {
        self.busy = false;
        self.live.clear();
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
        let w = cols.saturating_sub(1).max(10);
        let mut out = vec![];
        for (a, l) in &self.live {
            let head = format!(" {a} {} ", took(l.since.elapsed()));
            let done = Some(l.summary()).filter(|s| !s.is_empty());
            let rest = done.map_or(String::new(), |d| format!("· {d} "));
            let rest = cut(
                &format!("{rest}› {}", l.last),
                w.saturating_sub(head.width()),
            );
            out.push(format!("{}{}", super::tint(a, &head), ui::dim(&rest)));
        }
        if self.busy && self.live.is_empty() {
            out.push(ui::dim(" starting…"));
        }
        out.push(ui::dim(&"─".repeat(w)));
        let first = out.len();
        let (text, row, col) = self.editor.layout(w - 2);
        // A long text scrolls inside the box.
        let room = (rows / 3).max(1);
        let from = (row + 1).saturating_sub(room);
        for (i, l) in text.iter().enumerate().skip(from).take(room) {
            let mark = if i == 0 { "> " } else { "  " };
            if self.editor.text.is_empty() {
                let hint = if self.busy {
                    "write to the agents while they work"
                } else {
                    "write a message"
                };
                out.push(format!("{mark}{}", ui::dim(&cut(hint, w - 2))));
            } else {
                out.push(format!("{mark}{l}"));
            }
        }
        out.push(ui::dim(&"─".repeat(w)));
        let found = self.editor.matching();
        if found.is_empty() {
            let keys = if self.busy {
                "Enter sends · Ctrl+C stops them"
            } else {
                "/help · Ctrl+D leaves"
            };
            out.push(ui::dim(&cut(&format!(" {keys} · {}", self.status), w)));
        }
        for l in found.iter().take(6) {
            out.push(ui::dim(&cut(&format!(" {l}"), w)));
        }
        (out, first + row - from, col + 2)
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
    fn commands_are_offered_and_completed() {
        let mut e = typed("/te");
        assert!(e.matching()[0].starts_with("/team <goal>"));
        press(&mut e, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(e.text, "/team ");
        assert!(e.matching().is_empty());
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
            drawn: vec![],
            row: 0,
        };
        s.started("claude");
        s.activity("claude", &format!("Bash {}", "y".repeat(300)));
        for (cols, rows) in [(20, 6), (80, 24), (200, 50)] {
            let (lines, row, col) = s.panel(cols, rows);
            assert!(lines.iter().all(|l| visible(l) < cols), "{cols}");
            assert!(row < lines.len() && col < cols);
        }
        assert_eq!(s.finished("claude"), "1 command");
        // Nothing drawn by these tests.
        std::mem::forget(s);
    }
}
