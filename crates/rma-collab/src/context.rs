//! Shared context: one versioned list of what is known, supposed and disputed.
//!
//! `context.jsonl` is an append-only log of [`Change`]s; the version is the number of
//! changes. Only the user writes facts and decisions. An agent that labels something a
//! fact gets an interpretation, attributed to it.

use crate::message::USER;
use anyhow::{bail, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    Fact,
    Decision,
    Evidence,
    Hypothesis,
    Interpretation,
    Conclusion,
    Agreement,
    Disagreement,
    Question,
    /// Team mode: a piece of work with an owner (`to`) and a [`TaskState`].
    Task,
}

/// Where an open task stands. An approved or dropped one is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Todo,
    /// Its owner says it is done; another agent has to confirm.
    Review,
    /// A reviewer sent it back.
    Rework,
    /// Its owner can't do it.
    Blocked,
}

impl TaskState {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskState::Todo => "todo",
            TaskState::Review => "in review",
            TaskState::Rework => "rework",
            TaskState::Blocked => "blocked",
        }
    }
}

impl Topic {
    pub const ALL: [Topic; 10] = [
        Topic::Fact,
        Topic::Decision,
        Topic::Evidence,
        Topic::Hypothesis,
        Topic::Interpretation,
        Topic::Conclusion,
        Topic::Agreement,
        Topic::Disagreement,
        Topic::Question,
        Topic::Task,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Topic::Fact => "fact",
            Topic::Decision => "decision",
            Topic::Evidence => "evidence",
            Topic::Hypothesis => "hypothesis",
            Topic::Interpretation => "interpretation",
            Topic::Conclusion => "conclusion",
            Topic::Agreement => "agreement",
            Topic::Disagreement => "disagreement",
            Topic::Question => "question",
            Topic::Task => "task",
        }
    }

    pub fn heading(self) -> &'static str {
        match self {
            Topic::Fact => "Facts (from the user)",
            Topic::Decision => "Decisions (by the user)",
            Topic::Evidence => "Documents and evidence",
            Topic::Hypothesis => "Hypotheses",
            Topic::Interpretation => "Interpretations",
            Topic::Conclusion => "Conclusions (agents' opinions)",
            Topic::Agreement => "Agreements",
            Topic::Disagreement => "Disagreements",
            Topic::Question => "Open questions",
            Topic::Task => "Tasks",
        }
    }

    fn user_only(self) -> bool {
        matches!(self, Topic::Fact | Topic::Decision)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Change {
    Add {
        topic: Topic,
        author: String,
        text: String,
        /// Message it was stated in.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        /// Message it is about.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        about: Option<String>,
        /// Who should answer (questions).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<String>,
    },
    /// Settled or answered: kept in the log, no longer shown as open.
    Close {
        id: String,
        author: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// A task moves on; `to` hands it to another agent.
    Mark {
        id: String,
        author: String,
        state: TaskState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<String>,
    },
}

impl Change {
    pub fn author(&self) -> &str {
        match self {
            Change::Add { author, .. }
            | Change::Close { author, .. }
            | Change::Mark { author, .. } => author,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    /// `c1`, `c2`, …: the context version that added it.
    pub id: String,
    pub topic: Topic,
    pub author: String,
    pub text: String,
    pub source: Option<String>,
    pub about: Option<String>,
    pub to: Option<String>,
    pub open: bool,
    pub closed_by: Option<String>,
    pub note: Option<String>,
    /// Tasks only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<TaskState>,
    /// Times a task was sent back, and times its owner was blocked.
    #[serde(skip)]
    pub reworks: u32,
    #[serde(skip)]
    pub blocks: u32,
}

#[derive(Debug, Clone, Default)]
pub struct Context {
    pub version: usize,
    pub entries: Vec<Entry>,
}

impl Context {
    pub fn replay(changes: &[Change]) -> Self {
        let mut c = Context::default();
        for ch in changes {
            c.apply(ch);
        }
        c
    }

    pub fn apply(&mut self, ch: &Change) {
        self.version += 1;
        match ch {
            Change::Add {
                topic,
                author,
                text,
                source,
                about,
                to,
            } => self.entries.push(Entry {
                id: format!("c{}", self.version),
                topic: *topic,
                author: author.clone(),
                text: text.clone(),
                source: source.clone(),
                about: about.clone(),
                to: to.clone(),
                open: true,
                closed_by: None,
                note: None,
                state: (*topic == Topic::Task).then_some(TaskState::Todo),
                reworks: 0,
                blocks: 0,
            }),
            Change::Mark {
                id,
                state,
                note,
                to,
                ..
            } => {
                if let Some(e) = self.entries.iter_mut().find(|e| &e.id == id && e.open) {
                    e.state = Some(*state);
                    e.reworks += u32::from(*state == TaskState::Rework);
                    e.blocks += u32::from(*state == TaskState::Blocked);
                    if note.is_some() {
                        e.note = note.clone();
                    }
                    if to.is_some() {
                        e.to = to.clone();
                    }
                }
            }
            Change::Close { id, author, note } => {
                if let Some(e) = self.entries.iter_mut().find(|e| &e.id == id) {
                    e.open = false;
                    e.closed_by = Some(author.clone());
                    e.note = note.clone();
                }
            }
        }
    }

    pub fn open(&self, topic: Topic) -> impl Iterator<Item = &Entry> {
        self.entries
            .iter()
            .filter(move |e| e.open && e.topic == topic)
    }

    /// Tasks added after context version `base`, closed ones included.
    pub fn tasks(&self, base: usize) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(move |e| {
            e.topic == Topic::Task && e.id[1..].parse::<usize>().is_ok_and(|n| n > base)
        })
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Everything open, grouped, as Markdown.
    pub fn markdown(&self) -> String {
        let mut out = format!("# Shared context (version {})\n", self.version);
        for t in Topic::ALL {
            let mut items = self.open(t).peekable();
            if items.peek().is_none() {
                continue;
            }
            out.push_str(&format!("\n## {}\n\n", t.heading()));
            for e in items {
                out.push_str(&format!("- {}\n", e.line()));
            }
        }
        out
    }
}

impl Entry {
    pub fn line(&self) -> String {
        let mut who = self.author.clone();
        if let Some(t) = &self.to {
            who.push_str(&format!(" → {t}"));
        }
        if let Some(a) = &self.about {
            who.push_str(&format!(", on {a}"));
        }
        format!("[{}] ({who}) {}", self.id, self.text.replace('\n', " "))
    }
}

/// Check who may write what, before it reaches the log.
pub fn checked(change: Change) -> Result<Change> {
    if let Change::Add {
        topic,
        author,
        text,
        ..
    } = &change
    {
        if text.trim().is_empty() {
            bail!("empty {}", topic.as_str());
        }
        if topic.user_only() && author != USER {
            bail!("only the user can record a {}", topic.as_str());
        }
    }
    Ok(change)
}

/// One line of the notes block an agent may end its reply with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    Entry {
        topic: Topic,
        text: String,
        about: Option<String>,
        to: Option<String>,
    },
    /// An open question (`c7`) this reply answers.
    Answers(String),
    /// Team mode. A missing id means the task of the turn.
    Task {
        to: Option<String>,
        text: String,
    },
    Finished(Option<String>, String),
    Approve(Option<String>, String),
    Rework(Option<String>, String),
    Blocked(Option<String>, String),
    Drop(Option<String>, String),
    /// The user's goal is reached.
    Achieved,
    /// Nothing to add: a run ends when every agent says so.
    Done,
    /// Send me the full text of this older message.
    Need(String),
}

pub const NOTES_OPEN: &str = "<notes>";
pub const NOTES_CLOSE: &str = "</notes>";

/// Where the notes block begins. The tag must begin a line: a reply may mention `<notes>`
/// in its text.
pub fn notes_start(reply: &str) -> Option<usize> {
    reply
        .match_indices(NOTES_OPEN)
        .map(|(i, _)| i)
        .filter(|i| {
            reply[..*i]
                .rsplit('\n')
                .next()
                .is_none_or(|l| l.trim().is_empty())
        })
        .last()
}

/// Split a reply into prose and notes. Without a well-formed block it is all prose; lines
/// that aren't notes are ignored (they stay in the stored original).
pub fn parse_reply(reply: &str) -> (String, Vec<Note>) {
    let Some(start) = notes_start(reply) else {
        return (reply.trim().to_string(), vec![]);
    };
    let body = &reply[start + NOTES_OPEN.len()..];
    let (body, after) = body.split_once(NOTES_CLOSE).unwrap_or((body, ""));
    let prose = format!("{}\n{}", reply[..start].trim_end(), after.trim())
        .trim()
        .to_string();
    (prose, parse_notes(body))
}

fn parse_notes(body: &str) -> Vec<Note> {
    let mut out: Vec<Note> = vec![];
    for l in body.lines().filter(|l| !l.trim().is_empty()) {
        let mut found = parse_team_note(l);
        if found.is_empty() {
            found.extend(parse_note(l));
        }
        // A task written over several lines.
        if let ([], Some(Note::Task { text, .. })) = (&found[..], out.last_mut()) {
            text.push(' ');
            text.push_str(l.trim());
        }
        out.extend(found);
    }
    out
}

/// `task @codex: …`, `finished c12: …`, `approve c12 c13`, `achieved`.
fn parse_team_note(line: &str) -> Vec<Note> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"(?i)^\s*[-*]?\s*(task|finished|approved?|rework|blocked|drop|achieved)\b((?:[\s,]+(?:@[\w-]+|\[?c\d+\]?))*)\s*[:–—-]?\s*(.*)$",
        )
        .expect("valid pattern")
    });
    let Some(c) = re.captures(line) else {
        // `@codex: …`: models leave the word out (seen live).
        let l = line.trim().trim_start_matches(['-', '*']).trim_start();
        return l
            .strip_prefix('@')
            .and_then(|l| l.split_once(':'))
            .filter(|(to, text)| {
                !to.is_empty()
                    && to.chars().all(|c| c.is_alphanumeric() || "-_".contains(c))
                    && !text.trim().is_empty()
            })
            .map(|(to, text)| Note::Task {
                to: Some(to.to_lowercase()),
                text: text.trim().into(),
            })
            .into_iter()
            .collect();
    };
    let word = c[1].to_lowercase();
    let text = c[3].trim().to_string();
    let (mut to, mut ids) = (None, vec![]);
    for r in c[2].split(|c: char| c.is_whitespace() || c == ',') {
        let r = r.trim_matches(|c| matches!(c, '[' | ']'));
        match r.strip_prefix('@') {
            Some(name) => to = Some(name.to_lowercase()),
            None if !r.is_empty() => ids.push(Some(r.to_lowercase())),
            None => {}
        }
    }
    let make = match word.as_str() {
        "achieved" => return vec![Note::Achieved],
        "task" if text.is_empty() => return vec![],
        "task" => return vec![Note::Task { to, text }],
        "finished" => Note::Finished,
        "rework" => Note::Rework,
        "blocked" => Note::Blocked,
        "drop" => Note::Drop,
        _ => Note::Approve,
    };
    if ids.is_empty() {
        ids.push(None);
    }
    ids.into_iter().map(|i| make(i, text.clone())).collect()
}

fn parse_note(line: &str) -> Option<Note> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"(?i)^\s*[-*]?\s*(fact|evidence|hypothesis|interpretation|conclusion|agreement|disagreement|question|answers|need|done)((?:\s+(?:@[\w-]+|\[?[mc]\d+\]?))*)\s*(?::\s*(.*))?$",
        )
        .expect("valid pattern")
    });
    let c = re.captures(line)?;
    let text = c.get(3).map_or("", |m| m.as_str()).trim().to_string();
    let (mut about, mut to, mut ctx) = (None, None, None);
    let refs = c.get(2).map_or("", |m| m.as_str());
    // `answers: c7` and `need: m0004` are accepted too.
    let word = c[1].to_lowercase();
    let refs = if matches!(word.as_str(), "answers" | "need") {
        format!("{refs} {text}")
    } else {
        refs.to_string()
    };
    for r in refs.split_whitespace() {
        let r = r.trim_matches(|c| matches!(c, '[' | ']' | ',' | '.'));
        if let Some(name) = r.strip_prefix('@') {
            to = Some(name.to_lowercase());
        } else if let Some(n) = crate::message::parse_id(r) {
            about = Some(crate::message::format_id(n));
        } else if r.starts_with('c') && r[1..].parse::<u32>().is_ok() {
            ctx = Some(r.to_string());
        }
    }
    let topic = match word.as_str() {
        "answers" => return ctx.map(Note::Answers),
        "need" => return about.map(Note::Need),
        "done" => return Some(Note::Done),
        "evidence" => Topic::Evidence,
        "hypothesis" => Topic::Hypothesis,
        "conclusion" => Topic::Conclusion,
        "agreement" => Topic::Agreement,
        "disagreement" => Topic::Disagreement,
        "question" => Topic::Question,
        // "fact" too: agents don't get to state facts.
        _ => Topic::Interpretation,
    };
    (!text.is_empty()).then_some(Note::Entry {
        topic,
        text,
        about,
        to,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(topic: Topic, author: &str, text: &str) -> Change {
        Change::Add {
            topic,
            author: author.into(),
            text: text.into(),
            source: None,
            about: None,
            to: None,
        }
    }

    #[test]
    fn versions_and_closing() {
        let log = [
            add(Topic::Fact, "user", "f"),
            add(Topic::Question, "claude", "why?"),
            Change::Close {
                id: "c2".into(),
                author: "codex".into(),
                note: None,
            },
        ];
        let c = Context::replay(&log);
        assert_eq!(c.version, 3);
        assert_eq!(c.open(Topic::Question).count(), 0);
        assert_eq!(c.get("c2").unwrap().closed_by.as_deref(), Some("codex"));
        assert!(c.markdown().contains("- [c1] (user) f"));
        assert!(!c.markdown().contains("why?"));
    }

    #[test]
    fn agents_cannot_write_facts_or_decisions() {
        assert!(checked(add(Topic::Fact, "claude", "x")).is_err());
        assert!(checked(add(Topic::Decision, "codex", "x")).is_err());
        assert!(checked(add(Topic::Fact, "user", "x")).is_ok());
        let (_, n) = parse_reply("<notes>\nfact: the sky is green\n</notes>");
        assert!(
            matches!(
                &n[0],
                Note::Entry {
                    topic: Topic::Interpretation,
                    ..
                }
            ),
            "{n:?}"
        );
    }

    #[test]
    fn notes_are_parsed_leniently() {
        let r = "I think so.\n\n<notes>\n- disagreement m3: wrong cause\n* Question @Codex [m0002]: which log?\nanswers: c7\nneed m0004\nblah\nhypothesis:\n</notes>\n";
        let (prose, n) = parse_reply(r);
        assert_eq!(prose, "I think so.");
        assert_eq!(
            n,
            vec![
                Note::Entry {
                    topic: Topic::Disagreement,
                    text: "wrong cause".into(),
                    about: Some("m0003".into()),
                    to: None
                },
                Note::Entry {
                    topic: Topic::Question,
                    text: "which log?".into(),
                    about: Some("m0002".into()),
                    to: Some("codex".into())
                },
                Note::Answers("c7".into()),
                Note::Need("m0004".into()),
            ]
        );
        assert_eq!(parse_reply(" plain ").0, "plain");
        assert_eq!(parse_reply("x\n<notes>\ndone\n</notes>").1, [Note::Done]);
    }

    #[test]
    fn a_mention_of_the_tag_is_not_a_block() {
        let text = "Inside `<notes>` a fact becomes an interpretation.\n\nMore.";
        assert_eq!(parse_reply(text), (text.to_string(), vec![]));
        let r = parse_reply(&format!("{text}\n  <notes>\ndone\n</notes>"));
        assert_eq!(r, (text.to_string(), vec![Note::Done]));
    }

    #[test]
    fn tasks_are_understood_without_the_word_and_over_lines() {
        let r = parse_reply(
            "ok\n<notes>\n@Claude: [parallel] do A\n  - then B\n\ntask @codex: C\n</notes>",
        );
        let task = |to: &str, text: &str| Note::Task {
            to: Some(to.into()),
            text: text.into(),
        };
        assert_eq!(
            r.1,
            [
                task("claude", "[parallel] do A - then B"),
                task("codex", "C")
            ]
        );
    }

    #[test]
    fn team_notes() {
        let n = parse_reply(
            "x\n<notes>\n- task @Codex: do it; done when it runs\nfinished c12: ran\napprove c3, c4\n\
             rework [c5] - wrong\nachieved\ntaskforce: no\n</notes>",
        )
        .1;
        let id = |s: &str| Some(s.to_string());
        assert_eq!(
            n,
            [
                Note::Task {
                    to: id("codex"),
                    text: "do it; done when it runs".into()
                },
                Note::Finished(id("c12"), "ran".into()),
                Note::Approve(id("c3"), String::new()),
                Note::Approve(id("c4"), String::new()),
                Note::Rework(id("c5"), "wrong".into()),
                Note::Achieved,
            ]
        );
    }
}
