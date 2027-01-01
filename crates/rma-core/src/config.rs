//! `config.toml`. Every key has a default, so a missing file is a valid config.
//! See `config.toml.example` at the repo root for the documented version.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub daemon: DaemonConfig,
    pub rtk: RtkConfig,
    pub ledger: LedgerConfig,
    pub cache: CacheConfig,
    pub checkpoint: CheckpointConfig,
    pub budgets: BudgetConfig,
    pub handoff: HandoffConfig,
    pub map: MapConfig,
    pub deps: DepsConfig,
    pub proxy: ProxyConfig,
    pub guidance: GuidanceConfig,
    pub peers: PeersConfig,
    pub collaboration: CollaborationConfig,
}

/// Messages between Claude Code sessions on this machine, whatever account each one uses
/// (`rma account`, `rma mcp --peers`, docs/ACCOUNTS.md).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct PeersConfig {
    /// Hooks deliver waiting messages (on the next prompt or tool call) to sessions whose
    /// MCP server does not push them.
    pub enabled: bool,
    /// `rma account run` starts Claude Code with the peers MCP server as a development
    /// channel, so messages arrive at once, even in an idle session. Claude Code asks to
    /// confirm development channels; Team/Enterprise orgs must allow channels.
    pub channel: bool,
}

impl Default for PeersConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            channel: false,
        }
    }
}

/// How a message to every agent is discussed (`rma chat`, docs/COLLABORATION.md).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum CollabMode {
    /// Everyone answers alone; nobody is shown the others' answers.
    Independent,
    /// A meeting room: everyone answers at once, in their own voice. Work is talked over,
    /// planned, shared out, done in parallel and reviewed, all in sight.
    #[default]
    Room,
    /// A conversation: all answer at once, then each takes up what the others said.
    Collaborative,
    /// Round 1 alone, then criticism of each other's answers. No consensus required.
    Debate,
    /// Messages go to one agent at a time.
    Directed,
    /// Everyone answers, then the moderator organises the answers.
    Moderator,
    /// The agents work toward a goal: plan, share tasks, do them, review each other's
    /// work and check the result.
    Team,
    /// One voice: all agents answer apart, and one answer is made of theirs.
    Fusion,
}

/// `[collaboration]`: conversations between the user and several agents.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CollaborationConfig {
    pub enabled: bool,
    /// Mode of a new conversation.
    pub mode: CollabMode,
    /// A run ends when no agent has anything to add, at the latest after this many rounds; `/round` adds one at a time.
    pub max_rounds: u32,
    /// Turns (plan, task, review, check) a team may take before it waits for `/resume`.
    pub team_max_turns: u32,
    /// Agents of a round answer at the same time (collaborative mode is sequential).
    pub parallel: bool,
    /// Stop after every round until the user types `/round`.
    pub require_user_approval: bool,
    /// End a run when every agent only recorded agreement in a round (from round 2).
    pub stop_on_consensus: bool,
    /// Agent that writes `/summary`, and closes debates and moderator-mode rounds.
    /// "" = no moderator turn on its own; `/summary` then uses the first agent.
    pub moderator: String,
    /// An agent that takes longer than this is stopped; the others go on.
    pub turn_timeout_secs: u64,
    /// No new turn once the conversation has used this many tokens (0 = no limit).
    pub max_session_tokens: u64,
    pub context: CollabContextConfig,
    pub privacy: CollabPrivacyConfig,
    pub screen: CollabScreenConfig,
    /// `claude` and `codex` exist without being listed; a section overrides or adds one.
    pub agents: std::collections::BTreeMap<String, CollabAgentConfig>,
}

impl Default for CollaborationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: CollabMode::default(),
            max_rounds: 8,
            team_max_turns: 60,
            parallel: true,
            require_user_approval: false,
            stop_on_consensus: false,
            moderator: "claude".into(),
            turn_timeout_secs: 1800,
            max_session_tokens: 0,
            context: CollabContextConfig::default(),
            privacy: CollabPrivacyConfig::default(),
            screen: CollabScreenConfig::default(),
            agents: Default::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CollabContextConfig {
    /// Resume each agent's own CLI session and send only what it hasn't seen.
    /// false: a new session with a snapshot on every turn.
    pub incremental: bool,
    /// Snapshots use the last summary in place of the messages before it. The original
    /// messages are always kept on disk either way.
    pub summarize: bool,
    /// When an agent's CLI session has grown past this many tokens, its next turn starts a
    /// new one from a snapshot (0 = never).
    pub max_agent_tokens: u64,
    /// Most characters of past messages in a snapshot; older ones are listed by id.
    pub snapshot_chars: usize,
}

impl Default for CollabContextConfig {
    fn default() -> Self {
        Self {
            incremental: true,
            summarize: true,
            max_agent_tokens: 100_000,
            snapshot_chars: 24_000,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CollabPrivacyConfig {
    /// Replace e-mails, phones, CPF/CNPJ/SSN, IPs and `terms` by placeholders in what is
    /// sent to agents. The local history keeps the real text.
    pub anonymize: bool,
    /// Names and other words to hide as well.
    pub terms: Vec<String>,
}

/// What the chat's box looks like and how it calls the user.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CollabScreenConfig {
    /// When an agent asks for permission, and when work of more than 30 s is done.
    pub notify: Notify,
    /// No spinner, and a clock that moves every 10 s.
    pub reduced_motion: bool,
    /// Items on the right of the line under the box, in order; empty = the usual ones.
    pub status_line: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Notify {
    Off,
    /// The terminal's bell.
    #[default]
    Bell,
    /// The bell and a desktop notification, without anything of the conversation in it.
    Desktop,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AdapterKind {
    ClaudeCode,
    CodexCli,
    /// Any program: prompt on stdin, answer on stdout.
    Command,
    /// rma writes the prompt, the user brings the answer (`/import`).
    ManualBridge,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "lowercase")]
pub enum AgentAccess {
    /// Text only: no files, no commands.
    None,
    /// May read the project. Codex's read-only sandbox can read any file you can.
    Read,
    /// What the CLI does on its own in the project: read, edit and run commands, with the
    /// user's settings, instructions, hooks and permission rules. Agents take turns.
    #[default]
    Full,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CollabAgentConfig {
    pub enabled: bool,
    /// Default: by name for `claude` and `codex`; required for the others.
    pub adapter: Option<AdapterKind>,
    /// Program to run instead of `claude` / `codex`.
    pub binary: String,
    /// "" = the CLI's default.
    pub model: String,
    pub effort: String,
    pub access: AgentAccess,
    /// `claude_code` with full access: permission rules besides the user's own, such as
    /// `Bash(cargo test *)`. Nobody can approve a call in a chat.
    pub allow: Vec<String>,
    /// `claude_code`: account of `rma account` to use.
    pub account: String,
    /// `command` adapter: program and arguments.
    pub command: Vec<String>,
    /// Who receives the data, as shown to the user ("Google", "local model").
    pub provider: String,
}

impl Default for CollabAgentConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            adapter: None,
            binary: String::new(),
            model: String::new(),
            effort: String::new(),
            access: AgentAccess::Full,
            allow: vec![],
            account: String::new(),
            command: vec![],
            provider: String::new(),
        }
    }
}

impl CollaborationConfig {
    /// Every known agent, with the built-in ones filled in and `adapter` always set.
    pub fn resolved_agents(&self) -> Result<std::collections::BTreeMap<String, CollabAgentConfig>> {
        let mut out = self.agents.clone();
        out.entry("claude".into()).or_default();
        out.entry("codex".into()).or_default();
        for (name, a) in &mut out {
            if !crate::peers::valid_name(name)
                || matches!(name.as_str(), "user" | "rma" | "all" | "fusion")
            {
                anyhow::bail!("[collaboration.agents.{name}]: not a usable agent name");
            }
            if a.adapter.is_none() {
                a.adapter = match name.as_str() {
                    "claude" => Some(AdapterKind::ClaudeCode),
                    "codex" => Some(AdapterKind::CodexCli),
                    _ => anyhow::bail!("[collaboration.agents.{name}] needs an adapter"),
                };
            }
            if a.adapter == Some(AdapterKind::Command) && a.command.is_empty() {
                anyhow::bail!("[collaboration.agents.{name}] needs a command");
            }
        }
        Ok(out)
    }
}

/// Short notes injected when an agent starts, aimed at the two largest costs in
/// multi-agent runs: turns (each one re-sends the whole context) and subagent reports
/// (they stay in the caller's context for the rest of the session).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct GuidanceConfig {
    /// SubagentStart: subagents report only what the caller needs and batch independent
    /// read-only commands.
    pub enabled: bool,
    /// SessionStart: the same note (batch commands, answer directly) for the main agent.
    /// Off by default: in the benchmark it helped subagents but not independent sessions.
    pub main: bool,
    /// One line with branch, working-tree state and top-level layout (when no map is
    /// injected), so agents skip `git status` / `ls` to orient themselves.
    pub orientation: bool,
}

impl Default for GuidanceConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            main: false,
            orientation: true,
        }
    }
}

/// Phase 2: the opt-in API proxy (`rma-proxy`, docs/PROXY_DESIGN.md). Clients use it by
/// pointing `ANTHROPIC_BASE_URL` at `listen`. Observation (real `usage` per agent) is
/// always on; every transform is off by default.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ProxyConfig {
    /// Loopback address to listen on.
    pub listen: String,
    /// Where requests go (the API, or another proxy such as RTK's).
    pub upstream: String,
    /// P2: replace a tool result identical to an earlier one in the same conversation
    /// with a one-line reference. Deterministic over the conversation, so the prompt
    /// cache prefix stays stable from turn to turn.
    pub dedup_tool_results: bool,
    /// Only tool results at least this long are replaced.
    pub dedup_min_bytes: usize,
    /// P5: model per agent type, e.g. `Explore = "claude-haiku-5-5"`. Applied only to
    /// requests attributed to a subagent of that type. Empty = off.
    pub route: std::collections::BTreeMap<String, String>,
    /// P6: lower the reasoning effort of subagent requests (those carrying Claude Code's
    /// `x-claude-code-agent-id` header) to this level: `low`, `medium`, `high`. Only lowers
    /// an `output_config.effort` the client already sent; never raises it, never adds it.
    /// Empty = off.
    pub subagent_effort: String,
    /// P5b: model for every subagent request (Claude Code's `x-claude-code-agent-id`
    /// header), from the subagent's first request on, so one conversation never switches
    /// model. `route` (by agent type) wins when it applies. Empty = off.
    pub subagent_model: String,
    /// Larger request bodies are refused with 413.
    pub max_body_bytes: usize,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:8788".into(),
            upstream: "https://api.anthropic.com".into(),
            dedup_tool_results: false,
            dedup_min_bytes: 1024,
            route: Default::default(),
            subagent_effort: String::new(),
            subagent_model: String::new(),
            max_body_bytes: 64 << 20,
        }
    }
}

/// M7: reads inside dependency stores are keyed by the content of the files read, not by
/// the repo, so sessions in different repos share them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct DepsConfig {
    pub enabled: bool,
    /// Extra store directories (absolute; `~/` allowed). Detected automatically: Cargo
    /// registry sources and git checkouts, the Go module cache, the pnpm store.
    pub stores: Vec<String>,
    /// Directory names that hold vendored dependencies inside a repo. Only single files
    /// under them are content-keyed (a recursive search there obeys the repo's ignores).
    pub vendor_dirs: Vec<String>,
}

impl Default for DepsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            stores: vec![],
            vendor_dirs: ["vendor", "node_modules", "third_party"]
                .map(String::from)
                .to_vec(),
        }
    }
}

/// F4: keep subagent reports short. When a subagent's final report is longer than
/// `max_tokens` (estimated) by more than `slack_pct`, SubagentStop blocks once and asks
/// for a rewrite in these sections; the second stop always passes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct HandoffConfig {
    pub enabled: bool,
    pub max_tokens: u64,
    pub slack_pct: u64,
    pub sections: Vec<String>,
}

impl Default for HandoffConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_tokens: 800,
            slack_pct: 50,
            sections: [
                "Summary",
                "Files touched",
                "Decisions",
                "Open issues",
                "Next steps",
            ]
            .map(String::from)
            .to_vec(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum MapInject {
    /// Only on demand (`rtk_mult_agent map`, MCP `rma_map`).
    #[default]
    Off,
    /// Into every subagent at SubagentStart.
    Subagents,
    /// Subagents and the main agent (SessionStart).
    All,
}

/// F5: shared repo map.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct MapConfig {
    pub inject: MapInject,
    /// Hard cap (Claude Code caps injected context at 10,000 chars).
    pub max_chars: usize,
    /// M7: directories (other repos) this repo depends on that detection misses
    /// (absolute, `~/` or relative to the repo root). Their API maps are served by the
    /// `rma_deps_map` MCP tool and `rma map --api`.
    pub related: Vec<String>,
}

impl Default for MapConfig {
    fn default() -> Self {
        Self {
            inject: MapInject::Off,
            max_chars: 9_000,
            related: vec![],
        }
    }
}

/// F3: budgets on tool **output** an agent receives, in estimated tokens (bytes / 4).
/// 0 = no limit. All off by default.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct BudgetConfig {
    pub per_agent_soft: u64,
    pub per_agent_hard: u64,
    pub per_session_soft: u64,
    pub per_session_hard: u64,
    /// Across every session and repo on this machine (one daemon per user), over the last
    /// 24 hours (rolling window). 0 = off.
    pub global_daily_soft: u64,
    pub global_daily_hard: u64,
    /// Per-agent limits also apply to the main (user-driven) agent. Session limits always do.
    pub apply_to_main: bool,
    pub hard_action: HardAction,
}

impl BudgetConfig {
    pub fn any(&self) -> bool {
        self.per_agent_soft
            + self.per_agent_hard
            + self.per_session_soft
            + self.per_session_hard
            + self.global_daily_soft
            + self.global_daily_hard
            > 0
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum HardAction {
    /// PreToolUse deny for Bash and Read once over the hard limit.
    #[default]
    Deny,
    /// Only a one-time notice.
    Warn,
}

/// F7: copy session transcripts into the project so a closed/crashed agent can resume.
/// Zero token cost (hooks only copy files, print nothing).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CheckpointConfig {
    pub enabled: bool,
    /// Relative to the project dir. Gets a `.gitignore` with `*` (transcripts hold secrets).
    pub dir: String,
}

impl Default for CheckpointConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            dir: ".rma/sessions".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct DaemonConfig {
    /// Start `rmad` automatically when a hook finds no daemon.
    pub autostart: bool,
    /// Exit after this many seconds without requests (0 = never).
    pub idle_timeout_secs: u64,
    /// Socket read/write timeout used by hooks. Hooks fail open when it expires.
    pub request_timeout_ms: u64,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            autostart: true,
            idle_timeout_secs: 30 * 60,
            request_timeout_ms: 200,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct RtkConfig {
    /// `rtk` binary (name looked up on PATH, or absolute path). Works with `rtk` and `rtk-oss`.
    pub binary: String,
    /// Kill `rtk hook claude` after this long; the call then runs without RTK's rewrite.
    pub hook_timeout_ms: u64,
    /// Which RTK rewrites to keep in Claude Code's auto mode (rtk-ai/rtk#4627).
    pub auto_mode_rewrites: AutoModeRewrites,
}

impl Default for RtkConfig {
    fn default() -> Self {
        Self {
            binary: "rtk".into(),
            hook_timeout_ms: 5_000,
            auto_mode_rewrites: AutoModeRewrites::default(),
        }
    }
}

/// In auto mode, a rewrite without `permissionDecision: "allow"` loses the server's review
/// and costs a local classifier request (~1.5–3 s, billed on API accounts; see
/// `scripts/probe-4627.sh`). A rewrite that is allowed, or that an allow rule covers, does
/// not.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum AutoModeRewrites {
    /// Keep a rewrite only when it is allowed: by RTK, by rma's own check (which then says
    /// `allow`), or by an allow rule on the rewritten command. Otherwise the call runs as
    /// Claude sent it, without RTK's filtering.
    #[default]
    AllowedOnly,
    /// Keep every RTK rewrite, as outside auto mode.
    All,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct LedgerConfig {
    pub enabled: bool,
    /// Store the command text (otherwise only sizes and ids are recorded).
    pub record_commands: bool,
    /// Delete ledger rows older than this many days (0 = keep forever).
    pub retention_days: u64,
}

impl Default for LedgerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            record_commands: true,
            retention_days: 90,
        }
    }
}

/// Who shares cache entries (docs/STRATEGY.md §2).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CacheScope {
    /// Single-channel: each agent only reuses its own runs.
    Agent,
    /// Orchestrator and its subagents share.
    Session,
    /// Every session on the same repo state shares (multi-channel across terminals).
    Repo,
}

/// How cache keys identify the repository state (docs/STRATEGY.md §7).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum KeyMode {
    /// Absolute cwd and repo root are part of the key: two worktrees never share.
    #[default]
    Path,
    /// For commands whose output depends only on file contents (git, rg, grep, cat,
    /// head, tail, wc, sed -n, …) with relative arguments: HEAD plus a content hash of
    /// every modified/untracked file, relative cwd. Identical worktrees share results.
    /// Everything else stays path-keyed.
    Content,
}

/// What a same agent gets when it re-runs a command whose output it already received.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RepeatMode {
    /// One short "unchanged" line (once; the next identical run gets the full output).
    Pointer,
    /// The full output again, with a hit header.
    Full,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CacheConfig {
    pub enabled: bool,
    pub scope: CacheScope,
    pub repeat: RepeatMode,
    /// `path` (default) or `content` (share between identical git worktrees).
    pub key_mode: KeyMode,
    /// Entries older than this are never served.
    pub ttl_secs: u64,
    /// M7: `<tool> --version` / `--help` (fixed tool list) are cached independently of
    /// the repo, keyed by the binary, environment and toolchain files.
    pub versions: bool,
    /// M7, opt-in: repo-independent read-only commands that may be cached for
    /// `external_ttl_secs`, as prefixes (e.g. "docker ps", "kubectl get", "gh pr list",
    /// "npm view"). Their output changes on its own: every hit states its age.
    pub external: Vec<String>,
    pub external_ttl_secs: u64,
    /// Outputs larger than this (stdout + stderr) are not stored.
    pub max_output_bytes: u64,
    /// More modified/untracked paths than this: don't cache (key would be expensive).
    pub max_dirty_paths: usize,
    /// A Bash writer with no PostToolUse after this long is considered finished.
    pub writer_timeout_secs: u64,
    /// A non-cacheable command started with `run_in_background` makes the repo
    /// uncacheable for this long.
    pub background_volatile_secs: u64,
    /// Commands that may be cached, matched as prefixes of the command RTK runs
    /// (without the leading `rtk`). Built-in read-only checks still apply on top.
    pub allow: Vec<String>,
    /// F1b: a same agent re-reading an unchanged file range gets a short notice instead
    /// (once). Off by default until the benchmark shows Edit keeps working.
    pub read_dedup: bool,
    /// On by default: rma itself allows a read-only line whose segments are each covered by the
    /// user's allow rules or are exactly `sed -n 'N[,M]p' files` (no allow rule can say
    /// that: `Bash(sed -n *)` also matches `sed -n -i …`). Lets the cache serve the
    /// `sed -n` reads agents chain with `rg`, `grep`, `cat`.
    pub allow_sed_print: bool,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            scope: CacheScope::Repo,
            repeat: RepeatMode::Pointer,
            key_mode: KeyMode::Path,
            ttl_secs: 300,
            versions: true,
            external: vec![],
            external_ttl_secs: 30,
            max_output_bytes: 1_000_000,
            max_dirty_paths: 2_000,
            writer_timeout_secs: 600,
            background_volatile_secs: 600,
            allow: [
                "git status",
                "git log",
                "git diff",
                "git show",
                "git ls-files",
                "git grep",
                "git blame",
                "git branch",
                "ls",
                "tree",
                "read",
                "cat",
                "head",
                "tail",
                "wc",
                "grep",
                "rg",
                "find",
                "sed -n",
                // Test runners, linters, type checkers in check-only form; only passing
                // runs are stored (see `cmdline::build_check`).
                "cargo test",
                "cargo check",
                "cargo clippy",
                "cargo nextest",
                "cargo fmt",
                "go test",
                "go vet",
                "gofmt",
                "golangci-lint",
                "pytest",
                "py.test",
                "python -m pytest",
                "python3 -m pytest",
                "mypy",
                "pyright",
                "ruff",
                "black",
                "flake8",
                "pylint",
                "tsc",
                "lint",
                "eslint",
                "prettier",
                "jest",
                "vitest",
                "npx",
                "bunx",
                "pnpm test",
                "pnpm exec",
                "npm test",
                "npm run test",
                "yarn test",
                "bun test",
                "uv run",
                "poetry run",
            ]
            .map(String::from)
            .to_vec(),
            read_dedup: false,
            allow_sed_print: true,
        }
    }
}

impl Config {
    pub fn from_toml(text: &str) -> Result<Self> {
        toml::from_str(text).context("invalid rtk_mult_agent config")
    }

    /// Load from `path`; a missing file yields the defaults.
    pub fn load_from(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_toml(&text).with_context(|| path.display().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| path.display().to_string()),
        }
    }

    /// Load the user config (`$RMA_CONFIG` or the default location).
    pub fn load() -> Result<Self> {
        Self::load_from(&crate::paths::config_file())
    }

    /// Like [`Config::load`] but never fails: hooks must not break the agent because of a
    /// typo in the config. Errors are reported by `rtk_mult_agent doctor`.
    pub fn load_or_default() -> Self {
        Self::load().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_config_is_default() {
        assert_eq!(Config::from_toml("").unwrap(), Config::default());
    }

    #[test]
    fn partial_config_keeps_other_defaults() {
        let c = Config::from_toml("[rtk]\nbinary = \"rtk-oss\"\n").unwrap();
        assert_eq!(c.rtk.binary, "rtk-oss");
        assert_eq!(c.rtk.hook_timeout_ms, 5_000);
        assert!(c.daemon.autostart);
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(Config::from_toml("[daemon]\nautostrat = true\n").is_err());
    }

    #[test]
    fn collaboration_agents_are_merged_with_the_built_in_ones() {
        let c = Config::from_toml(
            "[collaboration]\nmode = \"moderator\"\n[collaboration.agents.codex]\nmodel = \"m\"\n\
             [collaboration.agents.web]\nadapter = \"manual_bridge\"\n",
        )
        .unwrap();
        let a = c.collaboration.resolved_agents().unwrap();
        assert_eq!(a.keys().collect::<Vec<_>>(), ["claude", "codex", "web"]);
        assert_eq!(a["codex"].adapter, Some(AdapterKind::CodexCli));
        assert_eq!(a["codex"].model, "m");
        assert_eq!(a["claude"].access, AgentAccess::Full);
        for bad in [
            "[collaboration.agents.x]\n",
            "[collaboration.agents.user]\nadapter = \"manual_bridge\"\n",
            "[collaboration.agents.x]\nadapter = \"command\"\n",
        ] {
            let c = Config::from_toml(bad).unwrap();
            assert!(c.collaboration.resolved_agents().is_err(), "{bad}");
        }
    }

    #[test]
    fn missing_file_is_default() {
        let dir = tempfile::tempdir().unwrap();
        let c = Config::load_from(&dir.path().join("nope.toml")).unwrap();
        assert_eq!(c, Config::default());
    }

    #[test]
    fn example_config_parses() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config.toml.example");
        let text = std::fs::read_to_string(path).unwrap();
        Config::from_toml(&text).unwrap();
    }
}
