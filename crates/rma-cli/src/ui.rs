//! Terminal styling for the CLI: ANSI colors when stdout is a terminal, plain text
//! otherwise (pipes, files, `NO_COLOR`). `CLICOLOR_FORCE=1` forces colors on.

use std::io::IsTerminal;
use std::sync::OnceLock;

fn env_set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty() && v != "0")
}

/// Whether stdout gets colors (decided once per process).
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if env_set("NO_COLOR") {
            return false;
        }
        if env_set("CLICOLOR_FORCE") {
            return true;
        }
        if std::env::var_os("TERM").is_some_and(|t| t == "dumb") {
            return false;
        }
        // Legacy Windows consoles print escape codes literally; modern hosts say who they are.
        if cfg!(windows) && !env_set("WT_SESSION") && !env_set("TERM_PROGRAM") {
            return false;
        }
        std::io::stdout().is_terminal()
    })
}

fn paint(code: &str, s: &str) -> String {
    if enabled() {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

pub fn bold(s: &str) -> String {
    paint("1", s)
}
pub fn dim(s: &str) -> String {
    paint("2", s)
}
pub fn green(s: &str) -> String {
    paint("32", s)
}
pub fn bold_green(s: &str) -> String {
    paint("1;32", s)
}
pub fn yellow(s: &str) -> String {
    paint("33", s)
}
pub fn red(s: &str) -> String {
    paint("31", s)
}
pub fn bold_red(s: &str) -> String {
    paint("1;31", s)
}
pub fn cyan(s: &str) -> String {
    paint("36", s)
}
pub fn bold_cyan(s: &str) -> String {
    paint("1;36", s)
}
pub fn magenta(s: &str) -> String {
    paint("35", s)
}

/// Columns to write in: the terminal's, at most 100 so that text stays readable.
pub fn width() -> usize {
    terminal_size::terminal_size()
        .map_or(80, |(w, _)| w.0 as usize)
        .clamp(30, 100)
}

/// Status marks for check lists.
pub fn ok_mark() -> String {
    bold_green("✓")
}
pub fn fail_mark() -> String {
    bold_red("✗")
}
pub fn warn_mark() -> String {
    paint("1;33", "!")
}

/// `1234` → `1.2k`, `2_500_000` → `2.5M`; small numbers stay exact.
pub fn human(n: u64) -> String {
    match n {
        0..=9_999 => n.to_string(),
        10_000..=999_999 => format!("{:.1}k", n as f64 / 1_000.0),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

/// `1 session`, `3 sessions`.
pub fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// A horizontal bar `width` cells wide, filled to `frac` (0..=1).
pub fn bar(frac: f64, width: usize) -> String {
    let frac = if frac.is_finite() {
        frac.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let full = (frac * width as f64).round() as usize;
    format!(
        "{}{}",
        green(&"━".repeat(full)),
        dim(&"─".repeat(width - full))
    )
}

/// Colors the leading verb of an install/uninstall plan line (`add …`, `remove …`).
pub fn plan_line(change: &str) -> String {
    let (verb, rest) = change.split_once(' ').unwrap_or((change, ""));
    let v = match verb {
        "add" => green(verb),
        "remove" => red(verb),
        _ => yellow(verb),
    };
    format!("{v} {rest}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_numbers() {
        assert_eq!(human(0), "0");
        assert_eq!(human(9_999), "9999");
        assert_eq!(human(48_210), "48.2k");
        assert_eq!(human(2_500_000), "2.5M");
    }

    #[test]
    fn bar_is_always_width_cells() {
        for f in [-1.0, 0.0, 0.33, 1.0, 7.0, f64::NAN] {
            let plain: String = bar(f, 20)
                .chars()
                .filter(|c| matches!(c, '━' | '─'))
                .collect();
            assert_eq!(plain.chars().count(), 20, "frac {f}");
        }
    }
}
