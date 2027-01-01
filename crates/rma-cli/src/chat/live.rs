//! What an agent at work is shown to be doing, made of what its CLI tells.

use rma_collab::activity::{Activity, PlanItem, PlanState, Tool};
use rma_collab::privacy::printable;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Steps kept to make the lines of the panel.
const KEPT: usize = 16;

/// Without news for this long, the panel says so.
const SILENCE: Duration = Duration::from_secs(20);

/// A command that takes longer shows the end of its output.
const SLOW: Duration = Duration::from_secs(3);

pub fn took(d: Duration) -> String {
    match d.as_secs() {
        s @ 0..60 => format!("{s}s"),
        s @ 60..3600 => format!("{}m{:02}s", s / 60, s % 60),
        s => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
    }
}

fn plural(n: usize, one: &str) -> Option<String> {
    (n > 0).then(|| format!("{n} {one}{}", if n == 1 { "" } else { "s" }))
}

fn one_line(s: &str) -> String {
    let s = printable(s);
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `s` in rows of at most `width` columns, broken between words where it can be.
fn wrap(s: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let (mut out, mut row, mut wide) = (vec![], String::new(), 0);
    for word in s.split_whitespace() {
        let w = word.width();
        if wide > 0 && wide + 1 + w > width {
            out.push(std::mem::take(&mut row));
            wide = 0;
        }
        if wide > 0 {
            row.push(' ');
            wide += 1;
        }
        for c in word.chars() {
            let w = c.width().unwrap_or(0);
            if wide + w > width {
                out.push(std::mem::take(&mut row));
                wide = 0;
            }
            row.push(c);
            wide += w;
        }
    }
    if wide > 0 {
        out.push(row);
    }
    out
}

/// A tool call in plain words: "Ran cargo test" when it is over, "Running cargo test"
/// while it goes on.
pub fn say(tool: &Tool, target: &str, over: bool) -> String {
    let target = one_line(target);
    let what = match tool {
        Tool::Read | Tool::Edit | Tool::Write => target.trim_start_matches("./").to_string(),
        Tool::Run => command_words(&target),
        Tool::Todo => String::new(),
        Tool::Other(name) => format!("{} {target}", one_line(name)).trim_end().into(),
        _ => target,
    };
    let (done, now) = match tool {
        Tool::Read => ("Read", "Reading"),
        Tool::Edit => ("Edited", "Editing"),
        Tool::Write => ("Wrote", "Writing"),
        Tool::Search => ("Searched", "Searching"),
        Tool::Run => ("Ran", "Running"),
        Tool::Web => ("Looked up", "Looking up"),
        Tool::Agent => ("Handed off:", "Handing off:"),
        Tool::Todo => ("Updated the to-do list", "Updating the to-do list"),
        Tool::Other(_) => ("Used", "Using"),
    };
    let verb = if over { done } else { now };
    format!("{verb} {what}").trim_end().into()
}

struct End {
    ok: bool,
    exit: Option<i32>,
    took: Duration,
    why: String,
}

impl End {
    /// "(exit 101): the last line of the error"; nothing when it went well.
    fn said(&self) -> String {
        if self.ok {
            return String::new();
        }
        let code = self.exit.map_or(String::new(), |c| format!(" (exit {c})"));
        let why = if self.why.is_empty() {
            String::new()
        } else {
            format!(": {}", self.why)
        };
        format!("{code}{why}")
    }
}

struct Step {
    id: String,
    tool: Tool,
    target: String,
    at: Instant,
    end: Option<End>,
    /// The end of its output so far, or what its subagent does now.
    tail: Vec<String>,
    /// Calls of its subagent.
    inner: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mark {
    Going,
    Ok,
    Failed,
}

/// A line under an agent's header.
pub struct Line {
    pub mark: Mark,
    pub text: String,
    /// How long it has been going on.
    pub age: Option<Duration>,
    /// Lines under it: the end of its output.
    pub tail: Vec<String>,
}

#[derive(PartialEq)]
enum Now {
    Thinking,
    Calling,
    Writing,
}

struct Retry {
    attempt: u32,
    max: u32,
    until: Instant,
    why: String,
}

/// An agent at work.
pub struct Live {
    pub since: Instant,
    heard: Instant,
    steps: Vec<Step>,
    /// Reads, edits, commands, others.
    did: [usize; 4],
    /// Files edited, with the lines added and removed where its CLI tells.
    files: BTreeMap<String, (u32, u32)>,
    now: Now,
    thought: String,
    text: Vec<String>,
    retry: Option<Retry>,
    pub plan: Vec<PlanItem>,
}

impl Live {
    pub fn new() -> Live {
        Live {
            since: Instant::now(),
            heard: Instant::now(),
            steps: vec![],
            did: [0; 4],
            files: BTreeMap::new(),
            now: Now::Thinking,
            thought: String::new(),
            text: vec![],
            retry: None,
            plan: vec![],
        }
    }

    /// Takes in what it does. A step that is over is returned in words, for the log of
    /// every step (Ctrl+O). `aloud`: its words may be shown.
    pub fn act(&mut self, a: &Activity, aloud: bool) -> Option<(Mark, String)> {
        self.heard = Instant::now();
        if !matches!(a, Activity::Retry { .. } | Activity::Context { .. }) {
            self.retry = None;
        }
        match a {
            Activity::ToolStarted {
                id,
                parent,
                tool,
                target,
            } => {
                if *tool == Tool::Edit || *tool == Tool::Write {
                    for f in target.split(", ").filter(|f| !f.is_empty()) {
                        self.files.entry(f.into()).or_default();
                    }
                }
                if let Some(p) = parent {
                    // A subagent's work is one line under the call that started it.
                    if let Some(s) = self.steps.iter_mut().find(|s| s.id == *p) {
                        s.inner += 1;
                        s.tail = vec![say(tool, target, false)];
                    }
                    return None;
                }
                let i = match tool {
                    Tool::Read | Tool::Search => 0,
                    Tool::Edit | Tool::Write => 1,
                    Tool::Run => 2,
                    _ => 3,
                };
                self.did[i] += 1;
                self.now = Now::Calling;
                self.text.clear();
                self.thought.clear();
                if self.steps.len() >= KEPT {
                    let old = self.steps.iter().position(|s| s.end.is_some());
                    self.steps.remove(old.unwrap_or(0));
                }
                self.steps.push(Step {
                    id: id.clone(),
                    tool: tool.clone(),
                    target: target.clone(),
                    at: Instant::now(),
                    end: None,
                    tail: vec![],
                    inner: 0,
                });
            }
            Activity::ToolOutput { id, tail } => {
                if let Some(s) = self.steps.iter_mut().find(|s| s.id == *id) {
                    let lines = printable(tail);
                    let lines = lines.lines().map(one_line).filter(|l| !l.is_empty());
                    s.tail = lines.collect();
                }
            }
            Activity::ToolEnded {
                id,
                ok,
                exit,
                summary,
            } => {
                let s = self.steps.iter_mut().rev().find(|s| s.id == *id)?;
                if s.end.is_some() {
                    return None;
                }
                let end = End {
                    ok: *ok,
                    exit: *exit,
                    took: s.at.elapsed(),
                    why: one_line(summary),
                };
                let mut text = say(&s.tool, &s.target, true) + &end.said();
                if end.took >= SLOW {
                    text.push_str(&format!(" · {}", took(end.took)));
                }
                s.tail.clear();
                s.end = Some(end);
                if self.steps.iter().all(|s| s.end.is_some()) {
                    self.now = Now::Thinking;
                }
                return Some((if *ok { Mark::Ok } else { Mark::Failed }, text));
            }
            Activity::Edited {
                path,
                added,
                removed,
            } => {
                let f = self.files.entry(path.clone()).or_default();
                f.0 += added;
                f.1 += removed;
            }
            Activity::Text { tail } => {
                self.now = Now::Writing;
                self.text.clear();
                if aloud {
                    let t = printable(tail);
                    self.text = t.lines().map(one_line).filter(|l| !l.is_empty()).collect();
                }
            }
            Activity::Thinking { summary } => {
                self.now = Now::Thinking;
                self.text.clear();
                if let Some(s) = summary {
                    self.thought = one_line(s);
                }
            }
            Activity::Plan { items } => self.plan = items.clone(),
            Activity::Retry {
                attempt,
                max,
                wait_ms,
                why,
            } => {
                self.retry = Some(Retry {
                    attempt: *attempt,
                    max: *max,
                    until: Instant::now() + Duration::from_millis((*wait_ms).min(86_400_000)),
                    why: one_line(why),
                });
            }
            // Kept by the panel: it outlives the turn.
            Activity::Context { .. } => {}
        }
        None
    }

    /// Its message is in the conversation: what was shown of it goes.
    pub fn said(&mut self) {
        self.text.clear();
        if self.now == Now::Writing {
            self.now = Now::Thinking;
        }
    }

    pub fn summary(&self) -> String {
        let [r, e, c, o] = self.did;
        let mut edits = plural(e, "edit");
        if let Some(s) = &mut edits {
            let n = self.files.len();
            if n > 0 && n != e {
                s.push_str(&format!(" in {n} file{}", if n == 1 { "" } else { "s" }));
            }
            let (a, r) = (self.files.values()).fold((0, 0), |(a, r), f| (a + f.0, r + f.1));
            if a + r > 0 {
                s.push_str(&format!(" +{a} −{r}"));
            }
        }
        [
            plural(r, "read"),
            edits,
            plural(c, "command"),
            plural(o, "other"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ")
    }

    /// What it does now, in a word or two.
    pub fn header(&self) -> String {
        if let Some(r) = &self.retry {
            let left = r.until.saturating_duration_since(Instant::now());
            // Rounded up: a countdown that ends in 1, not in 0.
            let left = left.as_millis().div_ceil(1000) as u64;
            let when = if left == 0 {
                "Trying again".into()
            } else {
                format!("Trying again in {}", took(Duration::from_secs(left)))
            };
            let why = if r.why.is_empty() {
                String::new()
            } else {
                format!(": {}", r.why)
            };
            return format!("{when} ({}/{}){why}", r.attempt, r.max);
        }
        let going = self.steps.iter().rev().find(|s| s.end.is_none());
        match (&self.now, going.map(|s| &s.tool)) {
            (Now::Writing, _) => "Writing",
            (_, Some(Tool::Read | Tool::Search | Tool::Web)) => "Exploring",
            (_, Some(Tool::Edit | Tool::Write)) => "Editing",
            (_, Some(Tool::Run)) => "Running",
            (_, Some(Tool::Agent)) => "Handing off",
            (_, Some(Tool::Todo | Tool::Other(_))) => "Working",
            _ => "Thinking",
        }
        .into()
    }

    /// How long it has said nothing, when that is long.
    pub fn silent(&self) -> Option<Duration> {
        Some(self.heard.elapsed()).filter(|d| *d >= SILENCE && self.retry.is_none())
    }

    /// "plan 2/5 · writes the tests".
    pub fn plan_line(&self) -> Option<String> {
        if self.plan.is_empty() {
            return None;
        }
        let done = (self.plan.iter())
            .filter(|i| i.state == PlanState::Done)
            .count();
        let now = self.plan.iter().find(|i| i.state == PlanState::Active);
        let now = now.map_or(String::new(), |i| format!(" · {}", one_line(&i.text)));
        Some(format!("plan {done}/{}{now}", self.plan.len()))
    }

    /// Its last steps, at most `steps` lines, reads in a row on one; then what it thinks
    /// or writes, the last `words` rows of `width` columns. `tail`: lines of a slow
    /// command's output.
    pub fn lines(&self, steps: usize, tail: usize, words: usize, width: usize) -> Vec<Line> {
        let mut out: Vec<Line> = vec![];
        let mut reads: Vec<String> = vec![];
        let flush = |reads: &mut Vec<String>, out: &mut Vec<Line>| {
            if !reads.is_empty() {
                out.push(Line {
                    mark: Mark::Ok,
                    text: format!("Read {}", std::mem::take(reads).join(", ")),
                    age: None,
                    tail: vec![],
                });
            }
        };
        // What is over first: what goes on stays last, whatever finished beside it.
        let (over, going): (Vec<_>, Vec<_>) = self.steps.iter().partition(|s| s.end.is_some());
        for s in over {
            let Some(end) = &s.end else { continue };
            if s.tool == Tool::Read && end.ok {
                let f = one_line(&s.target).trim_start_matches("./").to_string();
                if !reads.contains(&f) {
                    reads.push(f);
                }
                continue;
            }
            flush(&mut reads, &mut out);
            let mut text = say(&s.tool, &s.target, true);
            if s.tool == Tool::Edit || s.tool == Tool::Write {
                if let Some((a, r)) = self.files.get(&s.target).filter(|(a, r)| a + r > 0) {
                    text.push_str(&format!("  +{a} −{r}"));
                }
            }
            if s.inner > 0 {
                text.push_str(&format!(" · {} steps", s.inner));
            }
            out.push(Line {
                mark: if end.ok { Mark::Ok } else { Mark::Failed },
                text: text + &end.said(),
                age: None,
                tail: vec![],
            });
        }
        flush(&mut reads, &mut out);
        for s in going {
            let age = s.at.elapsed();
            let mut text = say(&s.tool, &s.target, false);
            if s.inner > 0 {
                text.push_str(&format!(" · {} steps", s.inner));
            }
            let show = age >= SLOW || s.inner > 0;
            let skip = s.tail.len().saturating_sub(tail);
            out.push(Line {
                mark: Mark::Going,
                text,
                age: Some(age),
                tail: if show {
                    s.tail[skip..].to_vec()
                } else {
                    vec![]
                },
            });
        }
        let skip = out.len().saturating_sub(steps);
        let mut out = out.split_off(skip);
        let said = match self.now {
            Now::Writing => (self.text.iter()).flat_map(|l| wrap(l, width)).collect(),
            Now::Thinking if !self.thought.is_empty() => vec![self.thought.clone()],
            _ => vec![],
        };
        if let Some((first, rest)) = said[said.len().saturating_sub(words)..].split_first() {
            out.push(Line {
                mark: Mark::Going,
                text: first.clone(),
                age: None,
                tail: rest.to_vec(),
            });
        }
        out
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

#[cfg(test)]
mod tests {
    use super::*;

    fn start(id: &str, tool: Tool, target: &str) -> Activity {
        Activity::ToolStarted {
            id: id.into(),
            parent: None,
            tool,
            target: target.into(),
        }
    }

    fn end(id: &str, exit: i32, summary: &str) -> Activity {
        Activity::ToolEnded {
            id: id.into(),
            ok: exit == 0,
            exit: Some(exit),
            summary: summary.into(),
        }
    }

    fn texts(l: &Live, n: usize) -> Vec<String> {
        l.lines(n, 2, 3, 80).into_iter().map(|l| l.text).collect()
    }

    #[test]
    fn steps_read_as_plain_words() {
        assert_eq!(
            say(&Tool::Read, "./lib/theme.dart", true),
            "Read lib/theme.dart"
        );
        let run = |c| say(&Tool::Run, c, true);
        assert_eq!(
            run("cd workstation; cat lib/theme.dart; (flutter analyze 2>&1 | tail -15)"),
            "Ran cat lib/theme.dart, flutter analyze, tail"
        );
        assert_eq!(
            run("/bin/bash -lc 'cd /x && rg -n foo lib | head -5'"),
            "Ran rg foo, head"
        );
        assert_eq!(
            run("cat a.log | rg -o \"(Row|Column)\" 2>/dev/null | sort"),
            "Ran cat a.log, rg (Row|Column), sort"
        );
        assert_eq!(say(&Tool::Edit, "src/a.rs", false), "Editing src/a.rs");
        assert_eq!(say(&Tool::Todo, "x", true), "Updated the to-do list");
        assert_eq!(
            say(&Tool::Other("mcp__x".into()), "a\nb\x1b[2J", true),
            "Used mcp__x a b[2J"
        );
    }

    #[test]
    fn steps_group_and_say_how_they_ended() {
        let mut l = Live::new();
        assert_eq!(l.header(), "Thinking");
        for (i, f) in ["a.rs", "b.rs", "a.rs"].iter().enumerate() {
            l.act(&start(&i.to_string(), Tool::Read, f), true);
            l.act(&end(&i.to_string(), 0, ""), true);
        }
        l.act(&start("t", Tool::Run, "cargo test"), true);
        assert_eq!(l.header(), "Running");
        assert_eq!(texts(&l, 5), ["Read a.rs, b.rs", "Running cargo test"]);
        let (mark, line) = l.act(&end("t", 101, "test x failed"), true).unwrap();
        assert_eq!(mark, Mark::Failed);
        assert_eq!(line, "Ran cargo test (exit 101): test x failed");
        // Told twice: once in the log.
        assert!(l.act(&end("t", 101, "test x failed"), true).is_none());
        l.act(&start("e", Tool::Edit, "c.rs"), true);
        l.act(
            &Activity::Edited {
                path: "c.rs".into(),
                added: 24,
                removed: 9,
            },
            true,
        );
        l.act(&end("e", 0, ""), true);
        assert_eq!(texts(&l, 1), ["Edited c.rs  +24 −9"]);
        assert_eq!(l.summary(), "3 reads, 1 edit +24 −9, 1 command");
        assert_eq!(l.header(), "Thinking");
    }

    #[test]
    fn many_steps_keep_the_one_going_on() {
        let mut l = Live::new();
        l.act(&start("long", Tool::Run, "cargo build"), true);
        for i in 0..50 {
            l.act(&start(&i.to_string(), Tool::Edit, &format!("f{i}")), true);
            l.act(&end(&i.to_string(), 0, ""), true);
        }
        assert_eq!(l.steps.len(), KEPT);
        assert_eq!(texts(&l, 2), ["Edited f49", "Running cargo build"]);
    }

    #[test]
    fn a_subagent_is_one_line_under_its_call() {
        let mut l = Live::new();
        l.act(&start("a", Tool::Agent, "explore the auth"), true);
        l.act(
            &Activity::ToolStarted {
                id: "b".into(),
                parent: Some("a".into()),
                tool: Tool::Read,
                target: "auth.rs".into(),
            },
            true,
        );
        l.act(&end("b", 0, ""), true);
        let lines = l.lines(3, 2, 3, 80);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "Handing off: explore the auth · 1 steps");
        assert_eq!(lines[0].tail, ["Reading auth.rs"]);
        assert_eq!(l.summary(), "1 other");
    }

    #[test]
    fn words_are_shown_only_aloud_and_go_when_said() {
        let mut l = Live::new();
        let text = Activity::Text {
            tail: "one\n\ntwo\nthree\nfour".into(),
        };
        l.act(&text, false);
        assert_eq!(
            (l.header().as_str(), l.lines(3, 2, 3, 80).len()),
            ("Writing", 0)
        );
        l.act(&text, true);
        let lines = l.lines(3, 2, 3, 80);
        assert_eq!((lines[0].text.as_str(), lines[0].tail.len()), ("two", 2));
        l.said();
        assert!(l.lines(3, 2, 3, 80).is_empty());
    }

    #[test]
    fn of_a_long_text_the_end_is_shown() {
        let mut l = Live::new();
        let words: Vec<String> = (0..200).map(|i| format!("w{i}")).collect();
        l.act(
            &Activity::Text {
                tail: words.join(" "),
            },
            true,
        );
        let lines = l.lines(3, 2, 3, 40);
        assert_eq!(lines[0].tail.len(), 2);
        assert!(lines[0].tail[1].ends_with("w199"));
        assert_eq!(wrap("日本語日本語", 8), ["日本語日", "本語"]);
    }

    #[test]
    fn a_retry_counts_down() {
        let mut l = Live::new();
        l.act(
            &Activity::Retry {
                attempt: 2,
                max: 10,
                wait_ms: 4_000,
                why: "overloaded".into(),
            },
            true,
        );
        assert_eq!(l.header(), "Trying again in 4s (2/10): overloaded");
        l.act(&Activity::Thinking { summary: None }, true);
        assert_eq!(l.header(), "Thinking");
    }
}
