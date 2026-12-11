//! Secret-like values in text that would otherwise be shared between agents (cache entries
//! served to *other* agents, findings board posts). Patterns are deliberately specific
//! (low false-positive rate); this is a safety net, not a scanner.

use regex::Regex;
use std::sync::OnceLock;

fn patterns() -> &'static [Regex] {
    static P: OnceLock<Vec<Regex>> = OnceLock::new();
    P.get_or_init(|| {
        [
            r"-----BEGIN (?:[A-Z]+ )?PRIVATE KEY-----",
            r"\bAKIA[0-9A-Z]{16}\b",
            r"\bgh[pousr]_[A-Za-z0-9]{36,}\b",
            r"\bgithub_pat_[A-Za-z0-9_]{40,}\b",
            r"\bsk-(?:ant-|proj-)?[A-Za-z0-9_\-]{20,}\b",
            r"\bxox[abprs]-[A-Za-z0-9-]{10,}\b",
            r"\bAIza[0-9A-Za-z_\-]{35}\b",
            r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b",
            r#"(?i)(?:\b|_)(?:password|passwd|secret|api[_-]?key|access[_-]?token|auth[_-]?token|client[_-]?secret)\b["']?\s*[:=]\s*["']?[^\s"',;]{8,}"#,
        ]
        .iter()
        .map(|p| Regex::new(p).expect("valid pattern"))
        .collect()
    })
}

pub fn contains_secret(text: &str) -> bool {
    patterns().iter().any(|r| r.is_match(text))
}

/// Replace secret-like values with `[REDACTED]`; returns the text and how many were replaced.
pub fn redact(text: &str) -> (String, usize) {
    let mut out = text.to_string();
    let mut n = 0;
    for r in patterns() {
        let count = r.find_iter(&out).count();
        if count > 0 {
            n += count;
            out = r.replace_all(&out, "[REDACTED]").into_owned();
        }
    }
    (out, n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_common_secrets() {
        for s in [
            "key AKIAIOSFODNN7EXAMPLE here",
            "token=ghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "ANTHROPIC_API_KEY=sk-ant-api03-abcdefghijklmnopqrstuvwxyz",
            "-----BEGIN RSA PRIVATE KEY-----",
            "DB_PASSWORD: hunter2hunter2",
            r#""client_secret": "abcdefgh12345678""#,
        ] {
            assert!(contains_secret(s), "{s}");
        }
    }

    #[test]
    fn ignores_ordinary_output() {
        for s in [
            "On branch main\nnothing to commit, working tree clean",
            "fn password_strength(p: &str) -> u8 {",
            "let token = lexer.next();",
            "src/secret.rs | 4 ++--",
        ] {
            assert!(!contains_secret(s), "{s}");
        }
    }

    #[test]
    fn redacts_and_counts() {
        let (r, n) = redact("a AKIAIOSFODNN7EXAMPLE b password=supersecret1");
        assert_eq!(n, 2);
        assert!(!r.contains("AKIA") && !r.contains("supersecret1"), "{r}");
    }
}
