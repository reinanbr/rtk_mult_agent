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
    /// Every session on this machine, last 24 hours.
    Global,
}

/// Estimated tokens of tool output received: by this agent, its session, and every
/// session on the machine over the last 24 hours.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Spent {
    pub agent: u64,
    pub session: u64,
    pub global_24h: u64,
}

/// Rolling window of the global budget.
pub const GLOBAL_WINDOW_MS: i64 = 24 * 3600 * 1000;

fn over(spent: u64, limit: u64) -> bool {
    limit > 0 && spent >= limit
}

/// Budget level for an agent. Hard limits first (agent, session, global), then soft.
pub fn level(c: &BudgetConfig, spent: Spent, is_main: bool) -> (Level, Scope) {
    let agent_limits = !is_main || c.apply_to_main;
    let a = |l| agent_limits && over(spent.agent, l);
    let s = |l| over(spent.session, l);
    let g = |l| over(spent.global_24h, l);
    if a(c.per_agent_hard) {
        (Level::Hard, Scope::Agent)
    } else if s(c.per_session_hard) {
        (Level::Hard, Scope::Session)
    } else if g(c.global_daily_hard) {
        (Level::Hard, Scope::Global)
    } else if a(c.per_agent_soft) {
        (Level::Soft, Scope::Agent)
    } else if s(c.per_session_soft) {
        (Level::Soft, Scope::Session)
    } else if g(c.global_daily_soft) {
        (Level::Soft, Scope::Global)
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
        Scope::Global => (
            st.global_tokens,
            c.global_daily_soft,
            c.global_daily_hard,
            "All sessions on this machine have, in the last 24 hours,",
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
        Scope::Global => (st.global_tokens, c.global_daily_hard, "global_daily_hard"),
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

    fn sp(agent: u64, session: u64, global_24h: u64) -> Spent {
        Spent {
            agent,
            session,
            global_24h,
        }
    }

    #[test]
    fn global_daily_limits_apply_to_everyone_including_main() {
        let c = BudgetConfig {
            global_daily_soft: 1000,
            global_daily_hard: 2000,
            ..Default::default()
        };
        assert_eq!(level(&c, sp(0, 0, 999), true).0, Level::Ok);
        assert_eq!(
            level(&c, sp(0, 0, 1000), true),
            (Level::Soft, Scope::Global)
        );
        assert_eq!(
            level(&c, sp(0, 0, 2000), false),
            (Level::Hard, Scope::Global)
        );
        // A session hard limit still decides first.
        let c2 = BudgetConfig {
            per_session_hard: 10,
            ..c
        };
        assert_eq!(
            level(&c2, sp(0, 10, 5000), false),
            (Level::Hard, Scope::Session)
        );
    }

    #[test]
    fn global_messages_name_the_global_setting() {
        let c = BudgetConfig {
            global_daily_hard: 50,
            ..Default::default()
        };
        let st = crate::protocol::BudgetStatus {
            global_tokens: 60,
            level: Level::Hard,
            scope: Scope::Global,
            ..Default::default()
        };
        assert!(deny_reason(&c, &st).contains("global_daily_hard"));
        assert!(deny_reason(&c, &st).contains("~60"));
        assert!(notice(&c, &st).contains("All sessions on this machine"));
    }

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
        assert_eq!(level(&c, sp(99, 0, 0), false).0, Level::Ok);
        assert_eq!(level(&c, sp(100, 0, 0), false), (Level::Soft, Scope::Agent));
        assert_eq!(level(&c, sp(200, 0, 0), false), (Level::Hard, Scope::Agent));
        assert_eq!(
            level(&c, sp(10, 600, 0), false),
            (Level::Soft, Scope::Session)
        );
        assert_eq!(
            level(&c, sp(150, 1000, 0), false),
            (Level::Hard, Scope::Session)
        );
    }

    #[test]
    fn main_agent_exempt_from_agent_limits_unless_configured() {
        let mut c = cfg();
        assert_eq!(level(&c, sp(5000, 0, 0), true).0, Level::Ok);
        assert_eq!(
            level(&c, sp(5000, 1000, 0), true),
            (Level::Hard, Scope::Session)
        );
        c.apply_to_main = true;
        assert_eq!(level(&c, sp(5000, 0, 0), true), (Level::Hard, Scope::Agent));
    }

    #[test]
    fn zero_means_unlimited() {
        assert_eq!(
            level(&BudgetConfig::default(), sp(u64::MAX, u64::MAX, 0), false).0,
            Level::Ok
        );
    }
}
