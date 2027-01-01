//! Team mode: the agents work toward the user's goal. rma decides whose turn it is from
//! what is on disk (the messages and the task board), so a run goes on after a stop or a
//! crash: plan → plan review → each task done, then reviewed by another agent → the goal
//! checked by two agents. They share the same files, so only tasks the plan marks as
//! independent are done at the same time.

use super::{Engine, Event, Speak};
use crate::context::{parse_reply, Change, Entry, Note, TaskState, Topic};
use crate::message::{parse_id, Kind, Message, USER};
use crate::prompt::{team_text, Brief, Task};
use crate::store::{Run, RunStatus};
use anyhow::{bail, Result};
use rma_core::config::{AgentAccess, CollabMode};
use std::collections::BTreeSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::Ordering;
use std::sync::mpsc;

/// Turns a goal can get at a time, whatever the configuration says.
pub const HARD_MAX_TURNS: u32 = 500;
/// More open tasks than this is not a plan.
const MAX_OPEN_TASKS: usize = 40;
/// Sent back this often, a task goes to another agent.
const REWORKS_PER_OWNER: u32 = 3;
/// Turns in a row that move nothing before the team stops to ask.
const MAX_IDLE: u32 = 3;

/// In the text of a task: it can be done while others with the mark are.
const PARALLEL: &str = "[parallel]";

/// Before the plan: everyone looks at the goal, at the same time.
const IDEAS: &str = "The user gave the team a goal. Before anyone plans, each agent looks at it on its own; the \
others do the same right now. Look at the project as far as the goal needs: what is there, what is wrong or missing. \
Then propose what to do, the most valuable to the user first, each with the files it concerns and how to check it, \
and say what you are unsure of. Be concrete and short. Don't change anything and write no notes block: the plan comes \
next, made from everybody's proposals.";

/// A turn that is going on.
struct Turned {
    round: u32,
    /// Of the shared context when it began.
    version: usize,
    step: Step,
}

#[derive(Debug, Clone)]
struct Step {
    agent: String,
    task: Task,
    /// Board entries this turn is about.
    ids: Vec<String>,
    owner: String,
}

enum Next {
    Do(Step),
    /// They all propose, before the plan.
    Ideas(Vec<String>),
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
                one: false,
                room: false,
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
    pub(super) fn workers(&self, agents: &[String], out: &BTreeSet<String>) -> Result<Vec<String>> {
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

    pub(super) fn team_run(&self, limit: Option<u32>) -> Result<()> {
        let limit = limit.unwrap_or(if self.cfg.require_user_approval {
            1
        } else {
            u32::MAX
        });
        let mut out = BTreeSet::new();
        let (mut idle, mut turns) = (0, 0);
        let mut failed = None;
        let mut running: Vec<Turned> = vec![];
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|scope| loop {
            let run = self.current_run()?;
            let stop =
                failed.is_some() || self.cancelled() || self.control.pause.load(Ordering::SeqCst);
            let mut step = None;
            if running.is_empty() {
                if let Some(e) = failed.take() {
                    return Err(e);
                }
                if stop {
                    return self.hold();
                }
                step = match self.next(&run, &out)? {
                    Next::Do(s) => Some(s),
                    Next::Ideas(who) => {
                        if let Err(e) = self.ideas(&who, &mut out) {
                            failed = Some(e);
                        }
                        continue;
                    }
                    Next::Done(by) => {
                        if run.one && !run.room {
                            self.report(&run)?;
                        }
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
            } else if !stop
                && self.cfg.parallel
                && idle < MAX_IDLE
                && run.round < run.max_rounds
                && turns < limit
            {
                match self.beside(&run, &out, &running) {
                    Ok(s) => step = s,
                    Err(e) => {
                        failed = Some(e);
                        continue;
                    }
                }
            }
            if let Some(step) = step {
                let begun = self
                    .update_run(|r| r.round += 1)
                    .and_then(|run| Ok((run, self.store.context()?.version)));
                let (run, version) = match begun {
                    Ok(x) => x,
                    Err(e) => {
                        failed = Some(e);
                        continue;
                    }
                };
                turns += 1;
                running.push(Turned {
                    round: run.round,
                    version,
                    step: step.clone(),
                });
                let tx = tx.clone();
                scope.spawn(move || {
                    let r = catch_unwind(AssertUnwindSafe(|| self.team_turn(&run, &step)))
                        .unwrap_or_else(|_| bail!("internal error in an agent's thread"));
                    let _ = tx.send((run.round, r));
                });
                continue;
            }
            // Whoever finishes first gets the next piece of work at once.
            let (round, result) = rx.recv()?;
            let Some(i) = running.iter().position(|t| t.round == round) else {
                continue;
            };
            let Turned { step, version, .. } = running.swap_remove(i);
            let applied = result.and_then(|m| {
                let Some(m) = m else {
                    return Ok(None);
                };
                let achieved = self.apply(&run, &step, &m, &out)?;
                let moved = self.store.context()?.version != version;
                // The plan's review may rightly change nothing.
                Ok(Some(moved || achieved || step.task == Task::PlanReview))
            });
            match applied {
                Err(e) => failed = Some(e),
                Ok(None) if self.cancelled() => {}
                Ok(None) => {
                    self.emit(Event::Notice(format!(
                        "{} is out for now: the others take over its work",
                        step.agent
                    )));
                    out.insert(step.agent);
                }
                Ok(Some(fine)) => {
                    idle = if fine { 0 } else { idle + 1 };
                    self.emit(Event::Board(self.board().unwrap_or_default()));
                }
            }
        })
    }

    /// Everyone proposes what to do, at the same time; the plan is made from all of it.
    fn ideas(&self, who: &[String], out: &mut BTreeSet<String>) -> Result<()> {
        let run = self.update_run(|r| r.round += 1)?;
        self.emit(Event::Notice(format!(
            "{} look at the goal, each on its own, and propose what to do",
            who.join(" and ")
        )));
        let upto = self.horizon()?;
        let one = |a: &str| {
            self.speak(Speak {
                agent: a,
                task: Task::Think,
                kind: Kind::Hypothesis,
                run: run.id,
                round: run.round,
                upto,
                blind: false,
                reply_to: Some(run.topic.clone()),
                dedup: Some(format!("run{}-ideas-{a}", run.id)),
                brief: Some(IDEAS.into()),
                read_only: true,
                shared: false,
            })
        };
        let ok: Vec<Result<bool>> = if self.cfg.parallel {
            std::thread::scope(|s| {
                let hs: Vec<_> = who.iter().map(|a| s.spawn(|| one(a))).collect();
                hs.into_iter()
                    .map(|h| {
                        h.join()
                            .unwrap_or_else(|_| bail!("internal error in an agent's thread"))
                    })
                    .collect()
            })
        } else {
            who.iter().map(|a| one(a)).collect()
        };
        for (a, ok) in who.iter().zip(ok) {
            if !ok? && !self.cancelled() {
                out.insert(a.clone());
            }
        }
        Ok(())
    }

    /// Open tasks that may be done at the same time: the leading ones marked so.
    fn lane(&self) -> Result<Vec<Entry>> {
        let mut v = self.board()?;
        v.retain(|e| e.open);
        let n = v.iter().take_while(|e| e.text.contains(PARALLEL)).count();
        v.truncate(n);
        Ok(v)
    }

    /// Something for a free agent to do while the others are at `running`.
    fn beside(
        &self,
        run: &Run,
        out: &BTreeSet<String>,
        running: &[Turned],
    ) -> Result<Option<Step>> {
        let lane = self.lane()?;
        let taken = |id: &String| running.iter().any(|t| t.step.ids.contains(id));
        if running.iter().any(|t| {
            t.step.ids.is_empty() || !t.step.ids.iter().all(|i| lane.iter().any(|e| &e.id == i))
        }) {
            return Ok(None);
        }
        let able = self.able(&run.agents, out);
        let workers = self.workers(&run.agents, out)?;
        for a in &able {
            if running.iter().any(|t| &t.step.agent == a) {
                continue;
            }
            let free = |s: TaskState| lane.iter().filter(move |e| is(e, s) && !taken(&e.id));
            let review = free(TaskState::Review).find(|e| after(&able, owner(e)) == *a);
            let (task, ids, who) = if let Some(e) = review {
                let same = free(TaskState::Review).filter(|x| x.to == e.to);
                (Task::Review, same.map(|e| e.id.clone()).collect(), owner(e))
            } else if let Some(e) = free(TaskState::Rework)
                .chain(free(TaskState::Todo))
                .find(|e| owner(e) == a && workers.contains(a))
            {
                (Task::Work, vec![e.id.clone()], owner(e))
            } else {
                continue;
            };
            return Ok(Some(Step {
                agent: a.clone(),
                task,
                ids,
                owner: who.into(),
            }));
        }
        Ok(None)
    }

    fn wait_for_user(&self, why: &str) -> Result<()> {
        self.update_run(|r| r.status = RunStatus::Paused)?;
        self.emit(Event::Notice(format!("the team needs you: {why}")));
        Ok(())
    }

    fn next(&self, run: &Run, out: &BTreeSet<String>) -> Result<Next> {
        self.deliver()?;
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
        // Proposals came out of everybody's thinking in `rma one` already.
        let proposed = ms.iter().any(|m| m.kind == Kind::Hypothesis);
        if !run.one && planners.is_empty() && !proposed && able.len() >= 2 {
            return Ok(Next::Ideas(able));
        }
        let said = ms.iter().filter(|m| m.kind != Kind::Hypothesis).count();
        let ctx = self.store.context()?;
        // A goal of one task: its review is the examination, and one check is enough.
        // So it is where the plan came out of everybody's thinking.
        let planned = ctx.tasks(run.base).count();
        let small = run.one || planned == 1;
        match planners[..] {
            [] if !run.one || planned == 0 => return step(lead, Task::Plan, vec![]),
            [p] if said == 1 && !small && able.iter().any(|a| *a != p.sender) => {
                return step(&after(&able, &p.sender), Task::PlanReview, vec![]);
            }
            _ => {}
        }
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
        if by.len() >= able.len().min(if small { 1 } else { 2 }) || order.is_empty() {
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
            ids: s.ids.clone(),
        });
        let board = self.board()?;
        let lane = self.lane()?;
        let shared = self.cfg.parallel
            && lane.len() > 1
            && !s.ids.is_empty()
            && s.ids.iter().all(|i| lane.iter().any(|e| &e.id == i));
        let team = self.workers(&run.agents, &BTreeSet::new())?;
        let brief = team_text(
            s.task,
            &Brief {
                goal: &run.topic,
                team: format!("@{}", team.join(", @")),
                board: board.iter().map(|e| board_line(e, &s.ids)).collect(),
                ids,
                owner: &s.owner,
                shared,
                one: run.one && !run.room,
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
            shared,
        })?;
        let ms = self.store.messages()?;
        Ok(ms
            .into_iter()
            .rev()
            .find(|m| ok && m.dedup_key.as_deref() == Some(&key)))
    }

    pub(super) fn add_task(
        &self,
        author: &str,
        to: Option<&String>,
        text: &str,
        source: &str,
        workers: &[String],
    ) -> Result<()> {
        let board = self.board()?;
        if board.iter().filter(|e| e.open).count() >= MAX_OPEN_TASKS {
            return Ok(());
        }
        let to = to
            .filter(|t| workers.contains(t))
            .unwrap_or_else(|| &workers[board.len() % workers.len()]);
        self.store.change(Change::Add {
            topic: Topic::Task,
            author: author.into(),
            text: text.into(),
            source: Some(source.into()),
            about: None,
            to: Some(to.clone()),
        })?;
        Ok(())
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
                    self.add_task(me, to.as_ref(), text, &m.id, &workers)?;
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
