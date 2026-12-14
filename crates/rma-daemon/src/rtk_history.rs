//! Best-effort, read-only correlation of RTK's `history.db` with our ledger.
//!
//! RTK's `commands` table has no session or agent column, and `invocation_id` is generated
//! by RTK itself (not settable from outside, checked on rtk 1.3.0). So a row is attributed to
//! a ledger call only if exactly one ledger call could have produced it:
//! same cwd (`project_path` is RTK's cwd), timestamp inside the call's Pre→Post window
//! (with slack), and RTK's `original_cmd` contained in the agent's command. Anything else is
//! counted as ambiguous and left out of the per-agent RTK numbers. We never write RTK's DB.

use anyhow::Result;
use rusqlite::{params, Connection, OpenFlags};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Window slack around a ledger call: RTK stamps rows at the end of its run, and the hook's
/// Pre/Post timestamps are taken in other processes.
pub const SLACK_BEFORE_MS: i64 = 1_000;
pub const SLACK_AFTER_MS: i64 = 2_000;

#[derive(Debug, Clone, PartialEq)]
pub struct RtkRow {
    pub ts_ms: i64,
    pub original_cmd: String,
    pub project_path: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub saved_tokens: u64,
}

/// A ledger Bash call that RTK rows may belong to.
#[derive(Debug, Clone)]
pub struct Call {
    pub id: i64,
    pub cwd: String,
    pub pre_ts_ms: i64,
    /// `None` while still running: counts as a candidate up to `now`.
    pub post_ts_ms: Option<i64>,
    /// Agent's command and RTK's rewrite (None if commands aren't recorded).
    pub cmds: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outcome {
    pub ambiguous: bool,
    pub rows: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub saved_tokens: u64,
}

impl Outcome {
    pub fn status(&self) -> &'static str {
        if self.ambiguous {
            "ambiguous"
        } else if self.rows > 0 {
            "matched"
        } else {
            "none"
        }
    }
}

/// `$RTK_DB_PATH`, else RTK's default (`dirs::data_local_dir()/rtk/history.db`).
pub fn default_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("RTK_DB_PATH").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let base = if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"))
    };
    Some(base.join("rtk/history.db"))
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Parse RFC 3339 (`2026-12-11T17:38:40.630291048+00:00`, `…Z`) to ms since the epoch.
pub fn parse_ts_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b' ') {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, se) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let mut i = 19;
    let mut ms = 0;
    if b.get(i) == Some(&b'.') {
        let start = i + 1;
        i = start;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        let frac = &s[start..i];
        let first3: String = frac.chars().chain("000".chars()).take(3).collect();
        ms = first3.parse::<i64>().ok()?;
    }
    let offset_min = match s.get(i..)? {
        "" | "Z" | "z" => 0,
        tz if tz.len() == 6 && matches!(&tz[..1], "+" | "-") => {
            let v = tz[1..3].parse::<i64>().ok()? * 60 + tz[4..6].parse::<i64>().ok()?;
            if &tz[..1] == "-" {
                -v
            } else {
                v
            }
        }
        _ => return None,
    };
    let secs = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se - offset_min * 60;
    Some(secs * 1000 + ms)
}

/// `YYYY-MM-DDTHH:MM:SS` in UTC (for coarse, index-friendly range queries).
pub fn format_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    let t = secs.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}",
        t / 3600,
        (t % 3600) / 60,
        t % 60
    )
}

/// Rows for `cwds` between `from_ms` and `to_ms`. Opens the DB read-only.
pub fn read_rows(path: &Path, cwds: &[String], from_ms: i64, to_ms: i64) -> Result<Vec<RtkRow>> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(std::time::Duration::from_millis(500))?;
    // Coarse text bounds widened by a day (timestamps may carry a local offset), then an
    // exact filter on the parsed time.
    let lo = format_utc(from_ms - 86_400_000);
    let hi = format_utc(to_ms + 86_400_000);
    let mut stmt = conn.prepare(
        "SELECT timestamp, original_cmd, project_path, input_tokens, output_tokens, saved_tokens
         FROM commands WHERE project_path = ?1 AND timestamp >= ?2 AND timestamp <= ?3",
    )?;
    let mut out = Vec::new();
    // RTK records its process cwd, which is canonical (macOS: /var → /private/var).
    let mut all: Vec<String> = Vec::new();
    for c in cwds {
        for v in [c.clone(), canonical(c)] {
            if !all.contains(&v) {
                all.push(v);
            }
        }
    }
    for cwd in &all {
        let rows = stmt.query_map(params![cwd, lo, hi], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?;
        for row in rows {
            let (ts, cmd, project, i, o, s) = row?;
            let Some(ts_ms) = parse_ts_ms(&ts) else {
                continue;
            };
            if ts_ms < from_ms || ts_ms > to_ms {
                continue;
            }
            out.push(RtkRow {
                ts_ms,
                original_cmd: cmd,
                project_path: project,
                input_tokens: i.max(0) as u64,
                output_tokens: o.max(0) as u64,
                saved_tokens: s.max(0) as u64,
            });
        }
    }
    Ok(out)
}

/// Words of RTK's `original_cmd` that must appear in the agent's command: the program and,
/// if it looks like a subcommand, the next word. RTK normalizes what it records (`ls` is
/// stored as `ls .`), so arguments are not compared.
fn key_words(cmd: &str) -> Vec<&str> {
    let mut w = cmd.split_whitespace();
    let mut out: Vec<&str> = w.next().into_iter().collect();
    if let Some(sub) = w.next() {
        if sub.chars().all(|c| c.is_ascii_lowercase() || c == '-') && !sub.starts_with('-') {
            out.push(sub);
        }
    }
    out
}

fn has_words(haystack: &str, words: &[&str]) -> bool {
    let tokens: Vec<&str> = haystack
        .split(|c: char| c.is_whitespace() || "|;&()".contains(c))
        .filter(|t| !t.is_empty())
        .collect();
    words.iter().all(|w| tokens.contains(w))
}

/// `p` with symlinks resolved, or unchanged if that fails.
fn canonical(p: &str) -> String {
    std::fs::canonicalize(p)
        .map(|c| c.display().to_string())
        .unwrap_or_else(|_| p.to_string())
}

fn candidate(c: &Call, r: &RtkRow, now_ms: i64) -> bool {
    let end = c.post_ts_ms.unwrap_or(now_ms);
    let words = key_words(r.original_cmd.trim());
    (c.cwd == r.project_path || canonical(&c.cwd) == r.project_path)
        && r.ts_ms >= c.pre_ts_ms - SLACK_BEFORE_MS
        && r.ts_ms <= end + SLACK_AFTER_MS
        && (c.cmds.is_empty() || words.is_empty() || c.cmds.iter().any(|x| has_words(x, &words)))
}

/// Attribute each RTK row to the single call that could have produced it.
pub fn correlate(calls: &[Call], rows: &[RtkRow], now_ms: i64) -> HashMap<i64, Outcome> {
    let mut out: HashMap<i64, Outcome> = calls.iter().map(|c| (c.id, Outcome::default())).collect();
    for r in rows {
        let cands: Vec<&Call> = calls.iter().filter(|c| candidate(c, r, now_ms)).collect();
        match cands.as_slice() {
            [] => {}
            [c] => {
                let o = out.get_mut(&c.id).expect("present");
                o.rows += 1;
                o.input_tokens += r.input_tokens;
                o.output_tokens += r.output_tokens;
                o.saved_tokens += r.saved_tokens;
            }
            many => {
                for c in many {
                    out.get_mut(&c.id).expect("present").ambiguous = true;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps() {
        let t = parse_ts_ms("2026-12-11T17:38:40.630291048+00:00").unwrap();
        assert_eq!(format_utc(t), "2026-12-11T17:38:40");
        assert_eq!(t % 1000, 630);
        assert_eq!(parse_ts_ms("2026-12-11T19:38:40.630+02:00"), Some(t));
        assert_eq!(parse_ts_ms("2026-12-11T17:38:40Z"), Some(t - 630));
        assert_eq!(parse_ts_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_ts_ms("garbage"), None);
    }

    fn call(id: i64, cwd: &str, pre: i64, post: Option<i64>, cmd: &str) -> Call {
        Call {
            id,
            cwd: cwd.into(),
            pre_ts_ms: pre,
            post_ts_ms: post,
            cmds: vec![cmd.into()],
        }
    }

    fn row(ts: i64, cwd: &str, cmd: &str, input: u64, output: u64) -> RtkRow {
        RtkRow {
            ts_ms: ts,
            original_cmd: cmd.into(),
            project_path: cwd.into(),
            input_tokens: input,
            output_tokens: output,
            saved_tokens: input - output,
        }
    }

    #[test]
    fn unique_matches_are_attributed_and_pipelines_summed() {
        let calls = [
            call(1, "/p", 10_000, Some(12_000), "cargo test 2>&1 | grep FAIL"),
            call(2, "/p", 20_000, Some(21_000), "git status"),
            call(3, "/q", 10_000, Some(12_000), "cargo test"),
        ];
        let rows = [
            row(11_000, "/p", "cargo test", 1000, 100),
            row(11_500, "/p", "grep FAIL", 50, 40),
            row(20_500, "/p", "git status", 300, 60),
            row(50_000, "/p", "git status", 1, 1), // outside every window
        ];
        let out = correlate(&calls, &rows, 60_000);
        assert_eq!(out[&1].rows, 2);
        assert_eq!(out[&1].input_tokens, 1050);
        assert_eq!(out[&1].saved_tokens, 910);
        assert_eq!(out[&2].status(), "matched");
        assert_eq!(out[&3].status(), "none", "other cwd");
    }

    #[test]
    fn rtk_normalized_commands_still_match() {
        let calls = [
            call(1, "/p", 10_000, Some(11_000), "ls"),
            call(2, "/p", 30_000, Some(31_000), "rg foo src"),
        ];
        let rows = [
            row(10_500, "/p", "ls .", 10, 10),
            row(30_500, "/p", "grep foo src", 10, 5),
        ];
        let out = correlate(&calls, &rows, 60_000);
        assert_eq!(out[&1].status(), "matched");
        assert_eq!(out[&2].status(), "none", "different program");
        assert!(has_words(
            "cargo test 2>&1 | grep FAIL",
            &key_words("grep FAIL")
        ));
        assert!(!has_words("lsof", &["ls"]));
    }

    #[test]
    fn concurrent_identical_calls_are_ambiguous() {
        let calls = [
            call(1, "/p", 10_000, Some(15_000), "git status"),
            call(2, "/p", 11_000, None, "git status"), // still running
        ];
        let out = correlate(&calls, &[row(12_000, "/p", "git status", 300, 60)], 13_000);
        assert!(out[&1].ambiguous && out[&2].ambiguous);
        assert_eq!(out[&1].input_tokens, 0);
    }

    #[test]
    fn reads_real_schema_read_only() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("history.db");
        let c = Connection::open(&path).unwrap();
        c.execute_batch(
            "CREATE TABLE commands (id INTEGER PRIMARY KEY, timestamp TEXT NOT NULL,
               original_cmd TEXT NOT NULL, rtk_cmd TEXT NOT NULL, input_tokens INTEGER NOT NULL,
               output_tokens INTEGER NOT NULL, saved_tokens INTEGER NOT NULL,
               savings_pct REAL NOT NULL, exec_time_ms INTEGER DEFAULT 0,
               project_path TEXT DEFAULT '', invocation_id TEXT);
             INSERT INTO commands VALUES (1, '2026-12-11T17:38:40.630291048+00:00', 'git status',
               'rtk git status', 300, 60, 240, 80.0, 5, '/p', 'abc');
             INSERT INTO commands VALUES (2, '2026-12-11T17:38:40.630291048+00:00', 'ls',
               'rtk ls', 9, 9, 0, 0.0, 5, '/other', 'def');",
        )
        .unwrap();
        drop(c);
        let t = parse_ts_ms("2026-12-11T17:38:40.630+00:00").unwrap();
        let rows = read_rows(&path, &["/p".into()], t - 10, t + 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].saved_tokens, 240);
        assert!(read_rows(&path, &["/p".into()], t + 100, t + 200)
            .unwrap()
            .is_empty());
    }
}
