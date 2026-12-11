//! F4: subagent handoff compression.
//!
//! A subagent's final message is what lands in the parent's context. Claude Code doesn't
//! let a hook rewrite it, but `SubagentStop` with `decision: block` makes the subagent
//! continue, and its *next* final message replaces the report (verified in M0). So: if the
//! report is clearly over budget, block **once** with a request to rewrite it in fixed
//! sections; the second stop (`stop_hook_active`) always passes. The extra turn costs the
//! subagent ~`max_tokens` of output; the parent saves `report - max_tokens` for the rest of
//! its session.

use rma_core::config::HandoffConfig;
use rma_core::estimate_tokens;
use serde::{Deserialize, Serialize};

/// Reason to give the subagent if its report should be rewritten; `None` = let it stop.
pub fn check(cfg: &HandoffConfig, report: &str, stop_hook_active: bool) -> Option<String> {
    if !cfg.enabled || stop_hook_active || cfg.max_tokens == 0 {
        return None;
    }
    let tokens = estimate_tokens(report.len() as u64);
    let limit = cfg.max_tokens + cfg.max_tokens * cfg.slack_pct / 100;
    if tokens <= limit {
        return None;
    }
    Some(rewrite_request(cfg, tokens))
}

pub fn rewrite_request(cfg: &HandoffConfig, tokens: u64) -> String {
    let sections = cfg
        .sections
        .iter()
        .map(|s| format!("## {s}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "rma handoff: your final report is ~{tokens} tokens; the parent agent keeps it in its \
         context, so rewrite it in at most ~{} tokens using these sections: {sections}. Keep \
         exact file paths, line numbers, commands and error messages the parent needs; drop \
         narration, repeated tool output and anything the parent can re-derive. Reply with \
         only the rewritten report.",
        cfg.max_tokens
    )
}

/// Structured handoff (MCP `rma_handoff`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Handoff {
    pub summary: String,
    #[serde(default)]
    pub files_touched: Vec<String>,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub open_issues: Vec<String>,
    #[serde(default)]
    pub next_steps: Vec<String>,
}

/// Canonical compact text of a handoff, truncated per section to fit `max_tokens`.
pub fn render(h: &Handoff, max_tokens: u64) -> String {
    let max_chars = (max_tokens.max(50) * 4) as usize;
    let mut out = format!("## Summary\n{}\n", h.summary.trim());
    for (title, items) in [
        ("Files touched", &h.files_touched),
        ("Decisions", &h.decisions),
        ("Open issues", &h.open_issues),
        ("Next steps", &h.next_steps),
    ] {
        if items.is_empty() {
            continue;
        }
        out.push_str(&format!("## {title}\n"));
        for i in items {
            out.push_str(&format!("- {}\n", i.trim()));
        }
    }
    if out.len() > max_chars {
        let mut cut = max_chars.saturating_sub(40);
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push_str("\n[rma: handoff truncated to budget]\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> HandoffConfig {
        HandoffConfig {
            enabled: true,
            max_tokens: 100,
            ..Default::default()
        }
    }

    #[test]
    fn long_report_is_sent_back_once() {
        let long = "x".repeat(4 * 200); // ~200 tokens > 150 (100 + 50% slack)
        let r = check(&cfg(), &long, false).unwrap();
        assert!(r.contains("~200 tokens") && r.contains("at most ~100 tokens"));
        assert!(r.contains("## Summary, ## Files touched"));
        assert_eq!(
            check(&cfg(), &long, true),
            None,
            "second stop always passes"
        );
    }

    #[test]
    fn short_or_disabled_passes() {
        assert_eq!(
            check(&cfg(), &"x".repeat(4 * 140), false),
            None,
            "within slack"
        );
        let off = HandoffConfig::default();
        assert_eq!(check(&off, &"x".repeat(100_000), false), None);
    }

    #[test]
    fn render_fits_budget() {
        let h = Handoff {
            summary: "Found the bug in parser.rs:42".into(),
            files_touched: vec!["src/parser.rs".into()],
            next_steps: vec!["add a test".into(); 200],
            ..Default::default()
        };
        let t = render(&h, 100);
        assert!(t.starts_with("## Summary\nFound the bug"));
        assert!(t.len() <= 400 + 40, "{}", t.len());
        assert!(t.ends_with("[rma: handoff truncated to budget]\n"));
        assert!(!render(
            &Handoff {
                summary: "ok".into(),
                ..Default::default()
            },
            100
        )
        .contains("##  "));
    }
}
