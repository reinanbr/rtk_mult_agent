//! Team mode: the agents work toward the user's goal. rma decides whose turn it is from
//! what is on disk (the messages and the task board), so a run goes on after a stop or a
//! crash: plan → plan review → each task done, then reviewed by another agent → the goal
//! checked by two agents. One turn at a time, because they share the same files.

use super::{Engine, Event, Speak};
use crate::context::{parse_reply, Change, Entry, Note, TaskState, Topic};
use crate::message::{parse_id, Kind, Message, USER};
use crate::prompt::{team_text, Brief, Task};
use crate::store::{Run, RunStatus};
use anyhow::{bail, Result};
use rma_core::config::{AgentAccess, CollabMode};
use std::collections::BTreeSet;
use std::sync::atomic::Ordering;

/// Turns a goal can get at a time, whatever the configuration says.
pub const HARD_MAX_TURNS: u32 = 500;
/// More open tasks than this is not a plan.
const MAX_OPEN_TASKS: usize = 40;
/// Sent back this often, a task goes to another agent.
const REWORKS_PER_OWNER: u32 = 3;
/// Turns in a row that move nothing before the team stops to ask.
const MAX_IDLE: u32 = 3;

#[derive(Debug)]
struct Step {
    agent: String,
    task: Task,
    /// Board entries this turn is about.
    ids: Vec<String>,
    owner: String,
}

enum Next {
    Do(Step),
    Done(Vec<String>),
    /// Can't go on without the user.
    Stuck(String),
}

/// The one after `who`, going round.
fn after(all: &[String], who: &str) -> String {
    let i = all.iter().position(|a| a == who).map_or(0, |i| i + 1);
    all[i % all.len()].clone()
}

fn is(e: &Entry, s: TaskState) -> bool {
    e.open && e.state == Some(s)
}

fn owner(e: &Entry) -> &str {
    e.to.as_deref().unwrap_or_default()
}

impl Engine {
    /// `/team`: a new goal.
    pub fn team(&self, goal: &str) -> Result<()> {
        if self.workers(&self.agents()?, &BTreeSet::new())?.is_empty() {
            bail!("team mode needs an agent that can work on files: --access full");
        }
        let agents = self.agents()?;
        let topic = self.post_user(&agents, Kind::UserMessage, None, goal)?;
        let c = self.store.context()?;
        for e in c.open(Topic::Task) {
            self.close(&e.id, Some("left from an earlier goal".into()))?;
        }
        let base = self.store.context()?.version;
        self.store.update_meta(|m| {
            m.runs += 1;
            m.run = Some(Run {
                id: m.runs,
                mode: CollabMode::Team,
                topic: topic.id.clone(),
                agents,
                round: 0,
                max_rounds: self.cfg.team_max_turns.clamp(1, HARD_MAX_TURNS),
                single: false,
                base,
                status: RunStatus::Open,
            });
        })?;
        self.begin();
        self.team_run(None)
    }

    /// Plain text in team mode: a goal, or something to add to the one being worked on.
    pub(super) fn team_say(&self, text: &str) -> Result<()> {
        match self.store.meta()?.run {
            Some(r) if r.mode == CollabMode::Team && r.status != RunStatus::Done => {
                self.post_to_all(text)?;
                self.emit(Event::Notice(
                    "the team goes on with your message (/team <goal> starts a new goal)".into(),
                ));
                self.team_resume(None)
            }
            _ => self.team(text),
        }
    }

    pub(super) fn team_resume(&self, limit: Option<u32>) -> Result<()> {
        let run = self.current_run()?;
        if run.status == RunStatus::Done {
            bail!("the goal was reached: /team <goal> for a new one");
        }
        // Whatever was in the way, the user has seen it.
        for e in self.store.context()?.tasks(run.base) {
            if is(e, TaskState::Blocked) {
                self.mark(e, USER, TaskState::Todo, None, None)?;
            }
        }
        self.update_run(|r| {
            r.status = RunStatus::Open;
            if r.round >= r.max_rounds {
                r.max_rounds = r.round + self.cfg.team_max_turns.clamp(1, HARD_MAX_TURNS);
            }
        })?;
        self.begin();
        self.team_run(limit)
    }

    /// Tasks of the current goal, closed ones included.
    pub fn board(&self) -> Result<Vec<Entry>> {
        let base = self.store.meta()?.run.map_or(0, |r| r.base);
        Ok(self.store.context()?.tasks(base).cloned().collect())
    }

    /// Agents rma can run that haven't failed.
    fn able(&self, agents: &[String], out: &BTreeSet<String>) -> Vec<String> {
        agents
            .iter()
            .filter(|a| !out.contains(*a) && !self.adapters[*a].manual())
            .cloned()
            .collect()
    }

    /// Those that can change files.
    fn workers(&self, agents: &[String], out: &BTreeSet<String>) -> Result<Vec<String>> {
        let mut v = self.able(agents, out);
        let conf = self.cfg.resolved_agents()?;
        v.retain(|a| {
            self.adapters[a].works_in_project()
                && conf.get(a).is_some_and(|c| c.access == AgentAccess::Full)
        });
        Ok(v)
    }

    fn mark(
        &self,
        e: &Entry,
        author: &str,
        state: TaskState,
        note: Option<String>,
        to: Option<String>,
    ) -> Result<()> {
        self.store.change(Change::Mark {
            id: e.id.clone(),
            author: author.into(),
            state,
            note,
            to,
        })?;
        Ok(())
    }

    fn team_run(&self, limit: Option<u32>) -> Result<()> {
        let limit = limit.unwrap_or(if self.cfg.require_user_approval {
            1
        } else {
            u32::MAX
        });
        let mut out = BTreeSet::new();
        let (mut idle, mut turns) = (0, 0);
        loop {
            let run = self.current_run()?;
            if self.cancelled() || self.control.pause.load(Ordering::SeqCst) {
                return self.hold();
            }
            let step = match self.next(&run, &out)? {
                Next::Do(s) => s,
                Next::Done(by) => {
                    self.update_run(|r| r.status = RunStatus::Done)?;
                    self.emit(Event::Notice(format!(
                        "goal reached, checked by {} ({} turns)",
                        by.join(" and "),
                        run.round
                    )));
                    return Ok(());
                }
                Next::Stuck(why) => return self.wait_for_user(&why),
            };
            if idle >= MAX_IDLE {
                return self.wait_for_user(&format!(
                    "{MAX_IDLE} turns without progress. Write what the team should do"
                ));
            }
            if run.round >= run.max_rounds {
                return self.wait_for_user(&format!(
                    "{} turns used (team_max_turns): /resume for more",
                    run.round
                ));
            }
            if turns >= limit {
                self.emit(Event::Notice(format!(
                    "turn {} done: /round for the next one, or write to steer the team",
                    run.round
                )));
                return Ok(());
            }
            let run = self.update_run(|r| r.round += 1)?;
            turns += 1;
            let version = self.store.context()?.version;
            match self.team_turn(&run, &step)? {
                None if self.cancelled() => return self.hold(),
                None => {
                    self.emit(Event::Notice(format!(
                        "{} is out for now: the others take over its work",
                        step.agent
                    )));
                    out.insert(step.agent);
                    continue;
                }
                Some(m) => {
                    let achieved = self.apply(&run, &step, &m, &out)?;
                    let moved = self.store.context()?.version != version;
                    // The plan's review may rightly change nothing.
                    let fine = moved || achieved || step.task == Task::PlanReview;
                    idle = if fine { 0 } else { idle + 1 };
                }
            }
            self.emit(Event::Board(self.board()?));
        }
    }

    fn wait_for_user(&self, why: &str) -> Result<()> {
        self.update_run(|r| r.status = RunStatus::Paused)?;
        self.emit(Event::Notice(format!("the team needs you: {why}")));
        Ok(())
    }

    fn next(&self, run: &Run, out: &BTreeSet<String>) -> Result<Next> {
        let able = self.able(&run.agents, out);
        let workers = self.workers(&run.agents, out)?;
        if workers.is_empty() {
            return Ok(Next::Stuck(
                "no agent can work now. Check their logins and limits, then /resume".into(),
            ));
        }
        let mut ms = self.store.messages()?;
        ms.retain(|m| m.run == run.id && run.agents.contains(&m.sender) && m.kind != Kind::Error);
        let step = |agent: &str, task, ids: Vec<&Entry>| {
            Ok(Next::Do(Step {
                agent: agent.into(),
                task,
                owner: ids.first().map_or("", |e| owner(e)).into(),
                ids: ids.iter().map(|e| e.id.clone()).collect(),
            }))
        };
        let lead = Some(&self.cfg.moderator)
            .filter(|m| workers.contains(m))
            .unwrap_or(&workers[0]);
        let planners: Vec<_> = ms.iter().filter(|m| m.kind == Kind::Plan).collect();
        match planners[..] {
            [] => return step(lead, Task::Plan, vec![]),
            [p] if ms.len() == 1 && able.iter().any(|a| *a != p.sender) => {
                return step(&after(&able, &p.sender), Task::PlanReview, vec![]);
            }
            _ => {}
        }
        let ctx = self.store.context()?;
        let tasks: Vec<&Entry> = ctx.tasks(run.base).filter(|e| e.open).collect();
        // Review first: mistakes are cheapest before others build on them.
        if let Some(e) = tasks.iter().find(|e| is(e, TaskState::Review)) {
            let same = tasks
                .iter()
                .filter(|x| is(x, TaskState::Review) && x.to == e.to)
                .copied()
                .collect();
            return step(&after(&able, owner(e)), Task::Review, same);
        }
        let todo = tasks
            .iter()
            .find(|e| is(e, TaskState::Rework))
            .or_else(|| tasks.iter().find(|e| is(e, TaskState::Todo)));
        if let Some(e) = todo {
            let who = if workers.iter().any(|w| w == owner(e)) {
                owner(e).to_string()
            } else {
                after(&workers, owner(e))
            };
            return step(&who, Task::Work, vec![e]);
        }
        if !tasks.is_empty() {
            let why: Vec<_> = tasks
                .iter()
                .map(|e| format!("{} {}", e.id, e.note.as_deref().unwrap_or_default()))
                .collect();
            return Ok(Next::Stuck(format!("{}. Answer here", why.join("; "))));
        }
        // Nothing open: the checks after the last piece of work count, if their author
        // had seen everything the user wrote.
        let all = self.store.messages()?;
        let topic = parse_id(&run.topic).unwrap_or(0);
        let mut by: Vec<String> = vec![];
        for m in ms.iter().rev().take_while(|m| m.kind == Kind::Check) {
            let seen = self.store.agent(&m.sender)?.delivered;
            let current = !all.iter().any(|u| {
                u.sender == USER
                    && u.seq() > topic
                    && u.is_for(&m.sender)
                    && !seen.contains(&u.seq())
            });
            if current
                && !by.contains(&m.sender)
                && parse_reply(&m.content).1.contains(&Note::Achieved)
            {
                by.push(m.sender.clone());
            }
        }
        // The lead goes last: it planned the work and knows the goal best.
        let mut order = able.clone();
        order.sort_by_key(|a| a == lead);
        order.retain(|a| !by.contains(a));
        if by.len() >= able.len().min(2) || order.is_empty() {
            by.reverse();
            return Ok(Next::Done(by));
        }
        step(&order[0], Task::Check, vec![])
    }

    fn team_turn(&self, run: &Run, s: &Step) -> Result<Option<Message>> {
        let ids = s.ids.join(" ");
        let (kind, what) = match s.task {
            Task::Plan => (Kind::Plan, "plans the work".into()),
            Task::PlanReview => (Kind::Plan, "examines the plan".into()),
            Task::Review => (Kind::Review, format!("reviews {ids} by {}", s.owner)),
            Task::Check => (Kind::Check, "checks the goal".into()),
            _ => (Kind::Work, format!("works on {ids}")),
        };
        self.emit(Event::Step {
            turn: run.round,
            max: run.max_rounds,
            agent: s.agent.clone(),
            what,
        });
        let board = self.board()?;
        let team = self.workers(&run.agents, &BTreeSet::new())?;
        let brief = team_text(
            s.task,
            &Brief {
                goal: &run.topic,
                team: format!("@{}", team.join(", @")),
                board: board.iter().map(|e| board_line(e, &s.ids)).collect(),
                ids,
                owner: &s.owner,
            },
        );
        let key = format!("run{}-round{}-{}", run.id, run.round, s.agent);
        let ok = self.speak(Speak {
            agent: &s.agent,
            task: s.task,
            kind,
            run: run.id,
            round: run.round,
            upto: self.horizon()?,
            blind: false,
            reply_to: Some(run.topic.clone()),
            dedup: Some(key.clone()),
            brief: Some(brief),
            read_only: false,
        })?;
        let ms = self.store.messages()?;
        Ok(ms
            .into_iter()
            .rev()
            .find(|m| ok && m.dedup_key.as_deref() == Some(&key)))
    }

    /// Move the board by the notes of a turn. An agent only decides what its turn is
    /// about: nobody approves their own work while there is someone else to do it.
    fn apply(&self, run: &Run, step: &Step, m: &Message, out: &BTreeSet<String>) -> Result<bool> {
        let notes = parse_reply(&m.content).1;
        let workers = self.workers(&run.agents, out)?;
        let me = m.sender.as_str();
        let first = step.ids.first();
        let find = |id: &Option<String>| -> Result<Option<Entry>> {
            let Some(id) = id.as_ref().or(first) else {
                return Ok(None);
            };
            Ok(self.board()?.into_iter().find(|e| &e.id == id && e.open))
        };
        let text = |t: &str| Some(t.to_string()).filter(|t| !t.is_empty());
        for n in &notes {
            match (n, step.task) {
                // Not while working or reviewing: the board would grow faster than it is
                // done (seen live). The final check finds what is missing.
                (Note::Task { to, text }, Task::Plan | Task::PlanReview | Task::Check) => {
                    let board = self.board()?;
                    if board.iter().filter(|e| e.open).count() >= MAX_OPEN_TASKS {
                        continue;
                    }
                    let to = to
                        .clone()
                        .filter(|t| workers.contains(t))
                        .unwrap_or_else(|| workers[board.len() % workers.len()].clone());
                    self.store.change(Change::Add {
                        topic: Topic::Task,
                        author: me.into(),
                        text: text.clone(),
                        source: Some(m.id.clone()),
                        about: None,
                        to: Some(to),
                    })?;
                }
                (Note::Drop(id @ Some(_), why), Task::Plan | Task::PlanReview | Task::Check) => {
                    if let Some(e) = find(id)? {
                        self.store.change(Change::Close {
                            id: e.id,
                            author: me.into(),
                            note: Some(format!("dropped: {why}")),
                        })?;
                    }
                }
                (Note::Finished(id, how), Task::Work) => {
                    // Also other tasks of its own that it did along the way.
                    if let Some(e) = find(id)?.filter(|e| {
                        !is(e, TaskState::Review) && (step.ids.contains(&e.id) || owner(e) == me)
                    }) {
                        self.mark(&e, me, TaskState::Review, text(how), Some(me.into()))?;
                    }
                }
                (Note::Blocked(id, why), Task::Work) => {
                    let Some(e) = find(id)?.filter(|e| step.ids.contains(&e.id)) else {
                        continue;
                    };
                    let why = format!("{me} was blocked: {why}");
                    self.mark(&e, me, TaskState::Blocked, Some(why), None)?;
                    // Another agent may manage; after everyone tried, the user decides.
                    if ((e.blocks + 1) as usize) < workers.len() {
                        let to = after(&workers, me);
                        self.mark(&e, me, TaskState::Todo, None, Some(to))?;
                    }
                }
                (Note::Rework(id, why), Task::Review) => {
                    if let Some(e) = find(id)?.filter(|e| step.ids.contains(&e.id)) {
                        let to = ((e.reworks + 1) % REWORKS_PER_OWNER == 0)
                            .then(|| after(&workers, owner(&e)));
                        let why = format!("sent back by {me}: {why}");
                        self.mark(&e, me, TaskState::Rework, Some(why), to)?;
                    }
                }
                (Note::Approve(id, how), Task::Review) => {
                    // Without an id: all it was given. Sent back in the same reply wins.
                    let ids = id.as_ref().map_or(&step.ids[..], std::slice::from_ref);
                    for i in ids.iter().filter(|i| step.ids.contains(i)) {
                        let back = notes.iter().any(
                            |n| matches!(n, Note::Rework(r, _) if r.as_ref().or(first) == Some(i)),
                        );
                        if back || find(&Some(i.clone()))?.is_none() {
                            continue;
                        }
                        self.store.change(Change::Close {
                            id: i.clone(),
                            author: me.into(),
                            note: text(how),
                        })?;
                    }
                }
                _ => {}
            }
        }
        // Forgot to say how it went: the reviewer finds out.
        if step.task == Task::Work {
            for e in self.board()?.iter().filter(|e| {
                step.ids.contains(&e.id)
                    && !notes.iter().any(|n| matches!(n, Note::Blocked(..)))
                    && (is(e, TaskState::Todo) || is(e, TaskState::Rework))
            }) {
                self.mark(e, me, TaskState::Review, None, Some(me.into()))?;
            }
        }
        Ok(step.task == Task::Check && notes.contains(&Note::Achieved))
    }
}

/// Open tasks in full, closed ones as a reminder.
fn board_line(e: &Entry, current: &[String]) -> String {
    let one = |s: &str| s.replace('\n', " ");
    if !e.open {
        let t: String = e.text.chars().take(80).collect();
        let how = match e.note.as_deref() {
            Some(n) if n.starts_with("dropped") => "dropped",
            _ => "approved",
        };
        return format!("- {} [{how}] {}\n", e.id, one(&t));
    }
    let state = e.state.map_or("", TaskState::as_str);
    let mut l = format!("- {} [{state}] @{}: {}", e.id, owner(e), one(&e.text));
    if let Some(n) = &e.note {
        let n = one(n);
        // The full note matters to whoever acts on it now.
        let cut = if current.contains(&e.id) { 2000 } else { 120 };
        l.push_str(&format!(" ({})", n.chars().take(cut).collect::<String>()));
    }
    l + "\n"
}
