//! Peers: Claude Code processes on this machine, each possibly signed in to a different
//! account (`rma account`), talking through the daemon. See docs/ACCOUNTS.md.

use crate::protocol::Msg;
use std::path::{Path, PathBuf};

/// Account name of the account directories' default: Claude Code's own `~/.claude`.
pub const DEFAULT_ACCOUNT: &str = "default";

/// Account of this process: `$RMA_ACCOUNT`, else the name of `$CLAUDE_CONFIG_DIR` (its
/// directory name), else [`DEFAULT_ACCOUNT`].
pub fn current_account() -> String {
    if let Some(a) = std::env::var("RMA_ACCOUNT").ok().filter(|a| valid_name(a)) {
        return a;
    }
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .and_then(|d| account_of_dir(&d))
        .unwrap_or_else(|| DEFAULT_ACCOUNT.to_string())
}

fn account_of_dir(dir: &Path) -> Option<String> {
    let name = dir.file_name()?.to_str()?;
    let name = name.strip_prefix('.').unwrap_or(name);
    if name == "claude" {
        return Some(DEFAULT_ACCOUNT.into());
    }
    let name = name.strip_prefix("claude-").unwrap_or(name);
    valid_name(name).then(|| name.to_string())
}

/// Account names: 1–32 of `a-z 0-9 - _`, starting with a letter or digit.
pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 32
        && n.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// The Claude Code process this one belongs to: `$CLAUDE_PID` (set for hooks and Bash),
/// else `parent` (an MCP stdio server is Claude Code's direct child).
pub fn claude_pid(parent: Option<u32>) -> Option<u32> {
    std::env::var("CLAUDE_PID")
        .ok()
        .and_then(|p| p.trim().parse().ok())
        .filter(|&p| p > 1)
        .or(parent.filter(|&p| p > 1))
}

/// Incoming messages as context for the receiving agent.
pub fn format_inbox(msgs: &[Msg]) -> String {
    let mut out = String::from(
        "[rma] Messages from other Claude Code sessions on this machine (reply with \
         rma_send if useful; don't answer mere acknowledgements):",
    );
    for m in msgs {
        out.push_str(&format!("\n- from {}: {}", m.from, m.text));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(valid_name("work"));
        assert!(valid_name("perso-2"));
        assert!(!valid_name(""));
        assert!(!valid_name("-x"));
        assert!(!valid_name("Work"));
        assert!(!valid_name("a/b"));
        assert!(!valid_name(&"a".repeat(33)));
    }

    #[test]
    fn account_from_dir() {
        assert_eq!(
            account_of_dir(Path::new("/h/.claude")).as_deref(),
            Some("default")
        );
        assert_eq!(
            account_of_dir(Path::new("/h/.claude-work")).as_deref(),
            Some("work")
        );
        assert_eq!(
            account_of_dir(Path::new("/d/accounts/perso")).as_deref(),
            Some("perso")
        );
        assert_eq!(account_of_dir(Path::new("/d/Weird Dir")), None);
    }
}
