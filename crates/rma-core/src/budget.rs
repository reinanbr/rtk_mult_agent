//! F3 budget levels. Pure functions shared by the hook, `rma exec` and the daemon.

use crate::config::BudgetConfig;
use serde::{Deserialize, Serialize};

#[derive(
    Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Default, Hash,
)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    #[default]
    Ok,
    Soft,
    Hard,
}

/// Which limit decided the level (for messages).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    #[default]
    Agent,
    Session,
}

fn over(spent: u64, limit: u64) -> bool {
    limit > 0 && spent >= limit
}

/// Level for an agent that has received `agent_tokens` (its session: `session_tokens`).
pub fn level(
    c: &BudgetConfig,
    agent_tokens: u64,
    session_tokens: u64,
    is_main: bool,
) -> (Level, Scope) {
    let agent_limits = !is_main || c.apply_to_main;
    let a = |l| agent_limits && over(agent_tokens, l);
    let s = |l| over(session_tokens, l);
    if a(c.per_agent_hard) {
        (Level::Hard, Scope::Agent)
    } else if s(c.per_session_hard) {
        (Level::Hard, Scope::Session)
    } else if a(c.per_agent_soft) {
        (Level::Soft, Scope::Agent)
    } else if s(c.per_session_soft) {
        (Level::Soft, Scope::Session)
    } else {
        (Level::Ok, Scope::Agent)
    }
}

/// One-time notice when an agent crosses a level (injected as PostToolUse context).
pub fn notice(c: &BudgetConfig, st: &crate::protocol::BudgetStatus) -> String {
    let (spent, soft, hard, who) = match st.scope {
        Scope::Agent => (
            st.agent_tokens,
            c.per_agent_soft,
            c.per_agent_hard,
            "This agent has",
        ),
        Scope::Session => (
            st.session_tokens,
            c.per_session_soft,
            c.per_session_hard,
            "This session's agents have",
        ),
    };
    let hard_txt = if hard > 0 {
        format!(" Hard limit: ~{hard}.")
    } else {
        String::new()
    };
    match st.level {
        Level::Hard => format!(
            "[rma budget] {who} received ~{spent} tokens of tool output, over the hard limit (~{hard}). \
             Stop exploring: summarize what you found and finish."
        ),
        _ => format!(
            "[rma budget] {who} received ~{spent} tokens of tool output (soft limit ~{soft}).{hard_txt} \
             Prefer targeted commands (grep -n, head/tail, --stat, line ranges). Repeated identical \
             commands and re-reads of unchanged files now return a short notice instead of the content."
        ),
    }
}

/// PreToolUse deny reason once over a hard limit.
pub fn deny_reason(c: &BudgetConfig, st: &crate::protocol::BudgetStatus) -> String {
    let (spent, hard, key) = match st.scope {
        Scope::Agent => (st.agent_tokens, c.per_agent_hard, "per_agent_hard"),
        Scope::Session => (st.session_tokens, c.per_session_hard, "per_session_hard"),
    };
    format!(
        "rma budget: ~{spent} tokens of tool output received, over the hard limit of ~{hard}. \
         Do not run more commands or reads: summarize what you found and finish. (The user can \
         raise [budgets] {key} in the rtk_mult_agent config.)"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> BudgetConfig {
        BudgetConfig {
            per_agent_soft: 100,
            per_agent_hard: 200,
            per_session_soft: 500,
            per_session_hard: 1000,
            ..Default::default()
        }
    }

    #[test]
    fn levels() {
        let c = cfg();
        assert_eq!(level(&c, 99, 0, false).0, Level::Ok);
        assert_eq!(level(&c, 100, 0, false), (Level::Soft, Scope::Agent));
        assert_eq!(level(&c, 200, 0, false), (Level::Hard, Scope::Agent));
        assert_eq!(level(&c, 10, 600, false), (Level::Soft, Scope::Session));
        assert_eq!(level(&c, 150, 1000, false), (Level::Hard, Scope::Session));
    }

    #[test]
    fn main_agent_exempt_from_agent_limits_unless_configured() {
        let mut c = cfg();
        assert_eq!(level(&c, 5000, 0, true).0, Level::Ok);
        assert_eq!(level(&c, 5000, 1000, true), (Level::Hard, Scope::Session));
        c.apply_to_main = true;
        assert_eq!(level(&c, 5000, 0, true), (Level::Hard, Scope::Agent));
    }

    #[test]
    fn zero_means_unlimited() {
        assert_eq!(
            level(&BudgetConfig::default(), u64::MAX, u64::MAX, false).0,
            Level::Ok
        );
    }
}
