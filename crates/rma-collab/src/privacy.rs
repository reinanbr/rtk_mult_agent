//! What leaves the machine and what reaches the terminal.
//!
//! Secrets are replaced before anything is stored ([`rma_core::redact`]). Pseudonyms are
//! applied only to what is sent to agents: the local history keeps the real text, and
//! answers are translated back with the session's own table.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Pseudonyms {
    /// (placeholder, original), in order of first use.
    pairs: Vec<(String, String)>,
}

fn patterns() -> &'static [(&'static str, Regex)] {
    static P: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    P.get_or_init(|| {
        [
            ("EMAIL", r"\b[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}\b"),
            // Brazilian CPF and CNPJ, US SSN.
            (
                "ID",
                r"\b(?:\d{3}\.\d{3}\.\d{3}-\d{2}|\d{2}\.\d{3}\.\d{3}/\d{4}-\d{2}|\d{3}-\d{2}-\d{4})\b",
            ),
            ("IP", r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b"),
            // Needs a country code, a parenthesised area code, or a 4–5/4 split after one.
            (
                "PHONE",
                r"(?:\+\d{1,3}[ .\-]?(?:\(?\d{2,3}\)?[ .\-]?)?\d{3,5}[ .\-]?\d{4}|\(\d{2,3}\) ?\d{3,5}[ .\-]?\d{4})\b",
            ),
        ]
        .into_iter()
        .map(|(n, p)| (n, Regex::new(p).expect("valid pattern")))
        .collect()
    })
}

impl Pseudonyms {
    fn placeholder(&mut self, label: &str, original: &str) -> String {
        if let Some((p, _)) = self
            .pairs
            .iter()
            .find(|(p, o)| o == original && p[1..].starts_with(label))
        {
            return p.clone();
        }
        let prefix = format!("[{label}_");
        let n = 1 + self
            .pairs
            .iter()
            .filter(|(p, _)| p.starts_with(&prefix))
            .count();
        let p = format!("{prefix}{n}]");
        self.pairs.push((p.clone(), original.to_string()));
        p
    }

    /// Replace the user's `terms` (any case, whole words) and e-mails, phones, ids and IPs.
    pub fn hide(&mut self, text: &str, terms: &[String]) -> String {
        let mut out = text.to_string();
        // Match complete addresses before replacing a name in their local part.
        for (label, re) in patterns() {
            out = re
                .replace_all(&out, |c: &regex::Captures| self.placeholder(label, &c[0]))
                .into_owned();
        }
        // Longest first, so "Ana Souza" wins over "Ana".
        let mut terms: Vec<&str> = terms.iter().map(|t| t.trim()).collect();
        terms.retain(|t| !t.is_empty());
        terms.sort_by_key(|t| std::cmp::Reverse(t.len()));
        for t in terms {
            let Ok(re) = Regex::new(&format!(r"(?i)(^|\W)({})(\W|$)", regex::escape(t))) else {
                continue;
            };
            let p = if re.is_match(&out) {
                self.placeholder("NAME", t)
            } else {
                continue;
            };
            // Twice: adjacent matches share the separator between them.
            for _ in 0..2 {
                out = re
                    .replace_all(&out, |c: &regex::Captures| format!("{}{p}{}", &c[1], &c[3]))
                    .into_owned();
            }
        }
        out
    }

    /// Put the originals back in an answer.
    pub fn reveal(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (p, o) in &self.pairs {
            out = out.replace(p.as_str(), o);
        }
        out
    }

    pub fn len(&self) -> usize {
        self.pairs.len()
    }
    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }
}

/// Text safe to print: agents' output must not drive the terminal (escape sequences,
/// carriage returns, bidirectional overrides).
pub fn printable(s: &str) -> String {
    s.chars()
        .filter(|&c| {
            c == '\n'
                || c == '\t'
                || !(c.is_control()
                    || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_with_stable_placeholders() {
        let mut p = Pseudonyms::default();
        let terms = vec!["Ana".to_string(), "Ana Souza".to_string()];
        let s = "ana souza (ana@x.org, 123.456.789-09, +55 11 98765-4321) e Ana; ana@x.org";
        let h = p.hide(s, &terms);
        assert_eq!(
            h,
            "[NAME_1] ([EMAIL_1], [ID_1], [PHONE_1]) e [NAME_2]; [EMAIL_1]"
        );
        assert_eq!(p.hide("Ana Souza", &terms), "[NAME_1]");
        assert_eq!(
            p.reveal("fale com [NAME_2] em [EMAIL_1]"),
            "fale com Ana em ana@x.org"
        );
        assert_eq!(p.len(), 5);
    }

    #[test]
    fn ordinary_text_is_untouched() {
        let mut p = Pseudonyms::default();
        let s = "v1.2.3, 10000-20000 rows, m0004, 2026-12-30, banana";
        assert_eq!(p.hide(s, &["ana".into()]), s);
        assert!(p.is_empty());
    }

    #[test]
    fn printable_drops_escapes() {
        assert_eq!(printable("a\x1b[2Jb\r\n\tc\u{202e}"), "a[2Jb\n\tc");
    }
}
