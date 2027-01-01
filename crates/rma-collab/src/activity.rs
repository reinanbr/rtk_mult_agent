//! What an agent is doing while it works, as its CLI tells it.
//!
//! Everything in here is for the user's eyes only: it is never written to disk and never
//! reaches another agent. Strings arrive ready to show: secrets replaced, no control
//! characters, paths relative to the project.

/// What a tool is for, whatever its CLI calls it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tool {
    Read,
    Edit,
    Write,
    Search,
    Run,
    Web,
    /// A subagent.
    Agent,
    Todo,
    /// Anything else, by its name: an MCP tool, a skill.
    Other(String),
}

impl Tool {
    /// By the name Claude Code gives its tools.
    pub fn named(name: &str) -> Tool {
        match name {
            "Read" => Tool::Read,
            "Edit" | "MultiEdit" | "NotebookEdit" => Tool::Edit,
            "Write" => Tool::Write,
            "Grep" | "Glob" => Tool::Search,
            "Bash" => Tool::Run,
            "WebFetch" | "WebSearch" => Tool::Web,
            "Task" | "Agent" => Tool::Agent,
            "TodoWrite" => Tool::Todo,
            n => Tool::Other(n.into()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanState {
    Pending,
    Active,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanItem {
    pub text: String,
    pub state: PlanState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Activity {
    ToolStarted {
        id: String,
        /// The call of the subagent this one belongs to.
        parent: Option<String>,
        tool: Tool,
        /// One line: a file, a command, a pattern.
        target: String,
    },
    /// The last lines of its output so far, replacing those sent before.
    ToolOutput {
        id: String,
        tail: String,
    },
    ToolEnded {
        id: String,
        ok: bool,
        exit: Option<i32>,
        /// One line: the last of the error when it failed; may be empty.
        summary: String,
    },
    /// Only when the CLI tells how much changed.
    Edited {
        path: String,
        added: u32,
        removed: u32,
    },
    /// The end of the answer as written so far, replacing what was sent before. Not a
    /// delta: a secret or a block of notes is only recognized once more of it is there,
    /// and by then a delta could not be taken back.
    Text {
        tail: String,
    },
    /// It thinks; `None` when its CLI doesn't say about what.
    Thinking {
        summary: Option<String>,
    },
    Plan {
        items: Vec<PlanItem>,
    },
    /// Its provider refused or limited the request and the CLI tries again.
    Retry {
        attempt: u32,
        max: u32,
        wait_ms: u64,
        why: String,
    },
    /// Size of the agent's own session, without its subagents'.
    Context {
        used: u64,
        window: Option<u64>,
    },
}

/// Bound snapshots after sanitizing or expanding pseudonyms.
pub(crate) fn tail(s: &str) -> String {
    let start = s.char_indices().rev().nth(599).map_or(0, |(i, _)| i);
    s[start..]
        .lines()
        .rev()
        .take(3)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n")
}
