//! The command line of a chat: `/all …`, `/codex …`, `/debate …`.

use crate::message::{parse_id, Kind, Message};
use anyhow::{bail, Context, Result};
use rma_core::config::CollabMode;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Plain text: handled in the conversation's mode.
    Say(String),
    All(String),
    Direct {
        agent: String,
        text: String,
    },
    Ask {
        agent: String,
        about: Option<String>,
        text: String,
    },
    Reply {
        id: String,
        text: String,
    },
    Debate(String),
    /// A goal for the agents to reach together.
    Team(String),
    /// One answer made of all agents' answers.
    Think(String),
    Tasks,
    /// Uncommitted changes in the project: the list, or one file's.
    Diff(Option<String>),
    Allow(Option<String>),
    /// `/model [agent [name|default]]`: who runs which model; change one in this conversation.
    Model {
        agent: Option<String>,
        name: Option<String>,
    },
    /// `/effort <agent> <level|default>`.
    Effort {
        agent: String,
        level: String,
    },
    Mode(Option<CollabMode>),
    Round,
    Pause,
    Resume,
    Stop,
    Summary,
    Agents,
    Context,
    History(Filter),
    Show(String),
    Consensus,
    Disagreements,
    Pending,
    Checkpoint(Option<String>),
    Fact(String),
    Hypothesis(String),
    Decide(String),
    Accept(String),
    Close {
        id: String,
        note: Option<String>,
    },
    Attach(String),
    Prompt(String),
    Import {
        agent: String,
        file: String,
    },
    Export(Option<String>),
    /// Agents, models, access, context, tokens and sessions, at a glance.
    Status,
    /// An answer (the last one, or by id) to the clipboard.
    Copy(Option<String>),
    /// Only the request, a line of what was done and the answer.
    Focus,
    /// The whole conversation in a pager.
    Transcript,
    /// Items of the line under the box; empty: say which there are.
    StatusLine(Vec<String>),
    Help,
    Quit,
    /// Not typed: turns of these agents the closed terminal cut off go on.
    GoOn(Vec<String>),
}

impl Command {
    /// Starts agents (so it can't run while others are working).
    pub fn runs_agents(&self) -> bool {
        use Command::*;
        matches!(
            self,
            Say(_)
                | All(_)
                | Direct { .. }
                | Ask { .. }
                | Reply { .. }
                | Debate(_)
                | Team(_)
                | Think(_)
                | Round
                | Resume
                | Summary
                | GoOn(_)
        )
    }
}

/// `/history from=claude to=codex round=2 type=critique last=10`
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub from: Option<String>,
    pub to: Option<String>,
    pub round: Option<u32>,
    pub run: Option<u32>,
    pub kind: Option<Kind>,
    pub last: Option<usize>,
}

impl Filter {
    pub fn parse(s: &str) -> Result<Self> {
        let mut f = Filter::default();
        for w in s.split_whitespace() {
            let (k, v) = w
                .split_once('=')
                .with_context(|| format!("{w:?}: filters look like from=claude round=2"))?;
            let n = || {
                v.parse::<u32>()
                    .with_context(|| format!("{k}: not a number"))
            };
            match k {
                "from" => f.from = Some(v.into()),
                "to" => f.to = Some(v.into()),
                "round" => f.round = Some(n()?),
                "run" => f.run = Some(n()?),
                "type" => f.kind = Some(v.parse()?),
                "last" => f.last = Some(n()? as usize),
                _ => bail!("unknown filter {k:?} (from, to, round, run, type, last)"),
            }
        }
        Ok(f)
    }

    pub fn apply<'a>(&self, ms: &'a [Message]) -> Vec<&'a Message> {
        let v: Vec<_> = ms
            .iter()
            .filter(|m| {
                self.from.as_ref().is_none_or(|x| x == &m.sender)
                    && self.to.as_ref().is_none_or(|x| m.is_for(x))
                    && self.round.is_none_or(|x| x == m.round)
                    && self.run.is_none_or(|x| x == m.run)
                    && self.kind.is_none_or(|x| x == m.kind)
            })
            .collect();
        let skip = self.last.map_or(0, |n| v.len().saturating_sub(n));
        v[skip..].to_vec()
    }
}

pub fn parse_mode(s: &str) -> Result<CollabMode> {
    Ok(match s {
        "room" => CollabMode::Room,
        "independent" => CollabMode::Independent,
        "collaborative" => CollabMode::Collaborative,
        "debate" => CollabMode::Debate,
        "directed" => CollabMode::Directed,
        "moderator" => CollabMode::Moderator,
        "team" => CollabMode::Team,
        "fusion" => CollabMode::Fusion,
        _ => bail!(
            "modes: room, independent, collaborative, debate, directed, moderator, team, fusion"
        ),
    })
}

pub fn mode_name(m: CollabMode) -> &'static str {
    match m {
        CollabMode::Room => "room",
        CollabMode::Independent => "independent",
        CollabMode::Collaborative => "collaborative",
        CollabMode::Debate => "debate",
        CollabMode::Directed => "directed",
        CollabMode::Moderator => "moderator",
        CollabMode::Team => "team",
        CollabMode::Fusion => "fusion",
    }
}

/// Whether `line` also speaks to an agent other than `first`: "@claude", "claude," or
/// "claude:", or its name opening a clause ("…, claude cuide do código"). A name merely
/// mentioned ("compare with what claude did") is not a call.
fn calls_another(line: &str, first: &str, agents: &[String]) -> bool {
    let words: Vec<&str> = line.split_whitespace().collect();
    words.iter().enumerate().skip(1).any(|(i, w)| {
        let bare = w
            .trim_start_matches('@')
            .trim_end_matches([',', ':', '!', '?', '.', ';']);
        let other = agents
            .iter()
            .any(|a| a.eq_ignore_ascii_case(bare) && !a.eq_ignore_ascii_case(first));
        let opens = words[i - 1].ends_with([',', ';', '.', ':', '!', '?'])
            || ["e", "and", "y", "et"].contains(&words[i - 1].to_lowercase().as_str());
        other && (w.starts_with('@') || w.ends_with([',', ':']) || opens)
    })
}

/// `agents`: the conversation's, each usable as `/<name>`.
pub fn parse(line: &str, agents: &[String]) -> Result<Command> {
    let line = line.trim();
    let Some(rest) = line.strip_prefix('/') else {
        if line.is_empty() {
            bail!("empty message");
        }
        // "codex, look at this", "@claude fix it": the one called answers, as in its own chat.
        let first = line.split_whitespace().next().unwrap_or_default();
        let name = first
            .trim_start_matches('@')
            .trim_end_matches([',', ':', '!', '?', '.', ';']);
        if let Some(a) = agents.iter().find(|a| a.eq_ignore_ascii_case(name)) {
            // "codex, the UI; claude, the code": a part for each, so it is for everyone.
            if line.len() > first.len() && !calls_another(line, a, agents) {
                return Ok(Command::Direct {
                    agent: a.clone(),
                    text: line.into(),
                });
            }
        }
        return Ok(Command::Say(line.into()));
    };
    let (word, arg) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let arg = arg.trim();
    let need = |what: &str| -> Result<String> {
        if arg.is_empty() {
            bail!("usage: /{word} {what}");
        }
        Ok(arg.to_string())
    };
    let two = |what: &str| -> Result<(String, String)> {
        match arg.split_once(char::is_whitespace) {
            Some((a, b)) => Ok((a.to_string(), b.trim().to_string())),
            None => bail!("usage: /{word} {what}"),
        }
    };
    let opt = || (!arg.is_empty()).then(|| arg.to_string());
    Ok(match word {
        "all" => Command::All(need("<message>")?),
        "ask" => {
            let (agent, text) = two("<agent> [message_id] <message>")?;
            let agent = agent.trim_start_matches('@').to_string();
            match text.split_once(char::is_whitespace) {
                Some((id, t)) if parse_id(id).is_some() => Command::Ask {
                    agent,
                    about: Some(id.into()),
                    text: t.trim().into(),
                },
                _ => Command::Ask {
                    agent,
                    about: None,
                    text,
                },
            }
        }
        "reply" => {
            let (id, text) = two("<message_id> <message>")?;
            if parse_id(&id).is_none() {
                bail!("{id:?} is not a message id (like m0004)");
            }
            Command::Reply { id, text }
        }
        "debate" => Command::Debate(need("<subject>")?),
        "team" => Command::Team(need("<goal>")?),
        "think" => Command::Think(need("<question>")?),
        "tasks" => Command::Tasks,
        "diff" => Command::Diff(opt()),
        "allow" => Command::Allow(opt()),
        "model" => {
            let mut w = arg.split_whitespace();
            let (agent, name) = (w.next().map(String::from), w.next().map(String::from));
            if let Some(a) = agent.as_ref().filter(|a| !agents.contains(a)) {
                bail!("{a:?} is not in this conversation: /model <agent> <model>");
            }
            Command::Model { agent, name }
        }
        "effort" => {
            let (agent, level) = two("<agent> <level> (low, medium, high, xhigh, max, default)")?;
            if !agents.contains(&agent) {
                bail!("{agent:?} is not in this conversation");
            }
            Command::Effort { agent, level }
        }
        "mode" => Command::Mode(opt().map(|m| parse_mode(&m)).transpose()?),
        "round" => Command::Round,
        "pause" => Command::Pause,
        "resume" => Command::Resume,
        "stop" => Command::Stop,
        "summary" => Command::Summary,
        "agents" => Command::Agents,
        "context" => Command::Context,
        "history" => Command::History(Filter::parse(arg)?),
        "show" => Command::Show(need("<message_id>")?),
        "consensus" => Command::Consensus,
        "disagreements" => Command::Disagreements,
        "pending" => Command::Pending,
        "checkpoint" => Command::Checkpoint(opt()),
        "fact" => Command::Fact(need("<fact>")?),
        "hypothesis" => Command::Hypothesis(need("<hypothesis>")?),
        "decide" => Command::Decide(need("<decision>")?),
        "accept" => Command::Accept(need("<context_id>")?),
        "close" => {
            let a = need("<context_id> [note]")?;
            let (id, note) = match a.split_once(char::is_whitespace) {
                Some((i, n)) => (i.to_string(), Some(n.trim().to_string())),
                None => (a, None),
            };
            Command::Close { id, note }
        }
        "attach" => Command::Attach(need("<file>")?),
        "prompt" => Command::Prompt(need("<agent>")?),
        "import" => {
            let (agent, file) = two("<agent> <file>")?;
            Command::Import { agent, file }
        }
        "export" => Command::Export(opt()),
        "status" => Command::Status,
        "copy" => Command::Copy(opt()),
        "focus" => Command::Focus,
        "transcript" => Command::Transcript,
        "statusline" => Command::StatusLine(arg.split_whitespace().map(String::from).collect()),
        "help" | "?" => Command::Help,
        "quit" | "exit" => Command::Quit,
        name if agents.iter().any(|a| a == name) => Command::Direct {
            agent: name.into(),
            text: need("<message>")?,
        },
        _ => bail!("unknown command /{word} (see /help)"),
    })
}

pub const HELP: &str = "\
Talk
  <text>                     send to the agents, handled in the current mode
  /all <text>                one answer from each, separately
  /<agent> <text>            to one agent (/claude or /codex …)
  /ask <agent> [id] <text>   a question; with a message id, the agent answers that message
  /reply <id> <text>         answer a message; its author goes next
  /debate <subject>          debate: own analysis, criticism, revision, moderator
  /think <question>          one answer made of what all agents think, each on its own
  /mode [name]               room (everyone at once, work in sight), independent,
                             collaborative, debate, directed, moderator, team,
                             fusion (as `rma one`: a single voice that also works)
Models
  /model                     which model each agent runs, and its effort
  /model <agent> <name>      another model for it in this conversation (default: undo)
  /effort <agent> <level>    how hard it thinks: low, medium, high, xhigh, max, default
Work
  /team <goal>               the agents plan, share the tasks, do them, review each other
                             and check the result; write at any time to steer them
  /tasks                     the task board
  /diff [file]               what is changed and not committed in the project
  /allow [rule]              in this conversation, let Claude Code run something without
                             asking: Bash(npm test *); network: let Codex use the
                             network and local ports; without a rule: the list
Control
  /round                     next round or team turn (one more, if the last is over)
  /pause  /resume  /stop     hold after this turn, go on, stop the agents now
  /checkpoint [name]         save the conversation as it is
Look (no tokens)
  /status                    agents, models, access, context, tokens and sessions
  /focus                     only your request, a line of what was done and the answer;
                             again: everything
  /transcript                the whole conversation in your pager
  /copy [id]                 the last answer, or that message, to the clipboard
  /statusline [items]        what the line under the box says
  /agents  /context  /pending  /disagreements  /consensus
  /history [from= to= round= run= type= last=]    /show <id>
Shared context
  /fact  /hypothesis  /decide <text>     /accept <c-id>  /close <c-id> [note]
  /attach <file>             send one text file to the agents
Agents rma can't run
  /prompt <agent>            a prompt to paste there
  /import <agent> <file>     bring the answer in
Other
  /summary (uses tokens)  /export [file.md|file.json]  /help  /quit
Keys
  Tab completes commands and @file names · Alt+Enter: new line · Up: earlier messages
  What you write while they work waits over the box: Up takes it back to change it
  Ctrl+R searches what you sent · Ctrl+G opens your editor · Ctrl+T all tasks and plans
  Ctrl+O shows or hides the work in detail · Ctrl+L draws the screen again
  Ctrl+C stops the agents · Ctrl+D leaves";

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<Command> {
        parse(s, &["claude".into(), "codex".into()])
    }

    #[test]
    fn commands_of_the_screen() {
        assert_eq!(p("/status").unwrap(), Command::Status);
        assert_eq!(
            p("/copy m0004").unwrap(),
            Command::Copy(Some("m0004".into()))
        );
        assert_eq!(
            p("/statusline state tokens").unwrap(),
            Command::StatusLine(vec!["state".into(), "tokens".into()])
        );
        for c in ["/status", "/copy", "/focus", "/transcript", "/statusline"] {
            assert!(HELP.contains(&format!("  {c} ")), "{c}");
            assert!(!p(c).unwrap().runs_agents());
        }
    }

    #[test]
    fn talking() {
        assert_eq!(p(" oi ").unwrap(), Command::Say("oi".into()));
        // Called by name, the agent answers alone; the name alone is just text.
        for called in ["codex veja isto", "Codex, veja isto", "@codex: veja isto"] {
            assert_eq!(
                p(called).unwrap(),
                Command::Direct {
                    agent: "codex".into(),
                    text: called.into()
                },
                "{called}"
            );
        }
        assert_eq!(p("codex").unwrap(), Command::Say("codex".into()));
        // A part for each: everyone hears it.
        for both in [
            "codex cuide do ui ux, claude, cuide do codigo",
            "codex: the UI; claude the code",
            "codex the UI and claude the code",
            "codex, ask @claude about it",
        ] {
            assert_eq!(p(both).unwrap(), Command::Say(both.into()), "{both}");
        }
        // The other only mentioned: still for the one called.
        let one = "codex compare with what claude did";
        assert!(matches!(p(one).unwrap(), Command::Direct { .. }), "{one}");
        assert_eq!(
            p("codexes are fine").unwrap(),
            Command::Say("codexes are fine".into())
        );
        assert_eq!(p("/all a  b").unwrap(), Command::All("a  b".into()));
        assert_eq!(
            p("/codex Analise isto").unwrap(),
            Command::Direct {
                agent: "codex".into(),
                text: "Analise isto".into()
            }
        );
        assert_eq!(
            p("/ask codex m0003 por quê?").unwrap(),
            Command::Ask {
                agent: "codex".into(),
                about: Some("m0003".into()),
                text: "por quê?".into()
            }
        );
        assert!(matches!(
            p("/ask codex por quê?").unwrap(),
            Command::Ask { about: None, .. }
        ));
        assert!(matches!(p("/reply m3 sim").unwrap(), Command::Reply { .. }));
        for bad in [
            "",
            "/all",
            "/reply x y",
            "/gemini oi",
            "/mode x",
            "/history a",
        ] {
            assert!(p(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn every_command_in_help_parses() {
        for w in HELP
            .split_whitespace()
            .map(|w| w.trim_matches(|c| matches!(c, '(' | ')' | ',')))
            .filter(|w| w.starts_with('/') && !w.contains('<') && *w != "/…")
        {
            let ok = ["", " x", " m1 x", " a b", " codex high"]
                .iter()
                .any(|a| p(&format!("{w}{a}")).is_ok());
            assert!(ok, "{w}");
        }
    }
}
