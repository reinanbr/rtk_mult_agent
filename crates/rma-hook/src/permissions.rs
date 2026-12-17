//! Own permission check for read-only commands RTK leaves alone (`no-rewrite`).
//!
//! rma never asks the user to approve `rma exec … -- <cmd>`: it wraps a command only when
//! the user's settings already allow the original. RTK makes that call for the commands
//! it rewrites; for the ones it doesn't (`sed -n`, `npm test`, `wc`, …) we make the same
//! call ourselves, more conservatively:
//!
//! - every segment of the line is read-only (checked by the caller) and matched by an
//!   `allow` rule (`Bash`, `Bash(*)`, `Bash(cmd:*)`, `Bash(cmd *)`, `Bash(exact)`) from
//!   managed, user, project or local settings;
//! - no `deny` or `ask` Bash rule names the same program as any segment, and no bare
//!   `Bash` deny/ask rule exists (we don't try to evaluate those patterns: any doubt and
//!   the call is left to Claude Code);
//! - no argument expands (`$VAR`, `$(…)`), the cwd is inside the project, and no
//!   argument is an absolute path outside it,
//!   starts with `~` or climbs out with `..` (Claude Code may prompt for paths outside
//!   the project even with an allow rule).
//!
//! With `cache.allow_sed_print`, a segment that is exactly `sed -n 'N[,M]p' files` needs
//! no allow rule (no rule can say that: `Bash(sed -n *)` also matches `sed -n -i`). The
//! other conditions still apply to it, deny/ask rules on `sed` included.
//!
//! Rules given only on the command line (`--allowedTools`) are invisible to hooks; such
//! calls simply aren't wrapped.

use rma_core::cmdline::{self, Parsed};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Rules {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    pub ask: Vec<String>,
}

impl Rules {
    fn add(&mut self, settings: &Value) {
        let perms = &settings["permissions"];
        for (key, list) in [
            ("allow", &mut self.allow),
            ("deny", &mut self.deny),
            ("ask", &mut self.ask),
        ] {
            if let Some(a) = perms[key].as_array() {
                list.extend(a.iter().filter_map(Value::as_str).map(String::from));
            }
        }
    }

    /// Rules from every settings file Claude Code reads for `project`.
    pub fn load(project: &Path) -> Self {
        let mut r = Rules::default();
        let user = std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude")));
        let mut files = vec![
            PathBuf::from("/etc/claude-code/managed-settings.json"),
            PathBuf::from("/Library/Application Support/ClaudeCode/managed-settings.json"),
            PathBuf::from(r"C:\ProgramData\ClaudeCode\managed-settings.json"),
            project.join(".claude/settings.json"),
            project.join(".claude/settings.local.json"),
        ];
        if let Some(u) = user {
            files.push(u.join("settings.json"));
            files.push(u.join("settings.local.json"));
        }
        for f in files {
            if let Ok(text) = std::fs::read_to_string(&f) {
                if let Ok(v) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
                    r.add(&v);
                }
            }
        }
        r
    }
}

/// The content of a `Bash(...)` rule; `Some("")` for a bare `Bash`.
fn bash_rule(rule: &str) -> Option<&str> {
    let r = rule.trim();
    if r == "Bash" {
        return Some("");
    }
    r.strip_prefix("Bash(")?.strip_suffix(')')
}

fn glob_match(pat: &str, text: &str) -> bool {
    let parts: Vec<&str> = pat.split('*').collect();
    if parts.len() == 1 {
        return pat == text;
    }
    let mut rest = text;
    for (i, p) in parts.iter().enumerate() {
        if i == 0 {
            let Some(r) = rest.strip_prefix(p) else {
                return false;
            };
            rest = r;
        } else if i == parts.len() - 1 {
            return rest.ends_with(p);
        } else {
            let Some(at) = rest.find(p) else {
                return false;
            };
            rest = &rest[at + p.len()..];
        }
    }
    true
}

/// Does an allow rule's content match one command (words joined by spaces)?
fn allow_matches(content: &str, cmd: &str) -> bool {
    if content.is_empty() || content == "*" {
        return true;
    }
    if let Some(prefix) = content.strip_suffix(":*") {
        return cmd == prefix || cmd.starts_with(&format!("{prefix} "));
    }
    if content.contains('*') {
        // `git diff *` also matches plain `git diff`, as Claude Code does.
        return glob_match(content, cmd)
            || content
                .strip_suffix(" *")
                .is_some_and(|p| !p.contains('*') && cmd == p);
    }
    content == cmd
}

/// First word of a rule's content (the program it is about).
fn rule_program(content: &str) -> &str {
    let w = content.split_whitespace().next().unwrap_or("");
    let w = w.split(':').next().unwrap_or(w);
    cmdline::basename(w)
}

/// `project` is canonical. An absolute path counts only when it is inside it.
fn path_ok(arg: &str, project: &Path) -> bool {
    use std::path::Component::{ParentDir, Prefix, RootDir};
    let path = Path::new(arg);
    // A backslash is a path separator only on Windows; elsewhere it is part of a name or
    // a regex (`rg "a\.b"`) and can't climb out of the project.
    if arg.starts_with('~')
        || (cfg!(windows) && arg.contains('\\'))
        || path.components().any(|c| c == ParentDir)
    {
        return false;
    }
    if path.is_absolute() {
        return path.starts_with(project);
    }
    // Rooted but not absolute: `/etc/passwd` or `C:x` on Windows (current drive's root, or
    // a drive's current directory). Outside the project as far as we can tell.
    !path.components().any(|c| matches!(c, Prefix(_) | RootDir))
}

/// Does a deny or ask rule match a segment of `parsed` as written? Used on RTK's rewritten
/// line (`rtk git status`): RTK checks those rules against the original command only
/// (rtk-ai/rtk#4646), and once rma wraps the line in `rma exec …`, or answers `allow`,
/// a rule written for the rewritten form would no longer apply.
pub fn ask_or_deny_matches(parsed: &Parsed, rules: &Rules) -> bool {
    let blocking: Vec<&str> = rules
        .deny
        .iter()
        .chain(&rules.ask)
        .filter_map(|r| bash_rule(r))
        .collect();
    parsed.segments.iter().any(|seg| {
        let text = seg.words.join(" ");
        blocking.iter().any(|c| allow_matches(c, &text))
    })
}

/// May rma itself allow (and wrap) this read-only line? `cwd` must be inside `project`.
pub fn own_allow(
    parsed: &Parsed,
    cwd: &Path,
    project: &Path,
    rules: &Rules,
    sed_print: bool,
) -> bool {
    if parsed.unsupported.is_some() || parsed.segments.is_empty() {
        return false;
    }
    let (Ok(cwd), Ok(project)) = (cwd.canonicalize(), project.canonicalize()) else {
        return false;
    };
    if !cwd.starts_with(&project) {
        return false;
    }
    let blocking: Vec<&str> = rules
        .deny
        .iter()
        .chain(&rules.ask)
        .filter_map(|r| bash_rule(r))
        .collect();
    if blocking.iter().any(|c| c.is_empty() || *c == "*") {
        return false;
    }
    for seg in &parsed.segments {
        // `$VAR` or `$(…)` can expand to a path outside the project, which `path_ok` can't
        // see in the literal text.
        if !seg.env.is_empty() || seg.has_expansion {
            return false;
        }
        let words = &seg.words;
        let Some(prog) = words.first().map(|w| cmdline::basename(w)) else {
            return false;
        };
        if words
            .iter()
            .skip(1)
            .any(|a| !a.starts_with('-') && !path_ok(a, &project))
        {
            return false;
        }
        if blocking.iter().any(|c| rule_program(c) == prog) {
            return false;
        }
        if sed_print && prog == "sed" && cmdline::sed_print_only(&words[1..]) {
            continue;
        }
        let text = words.join(" ");
        let allowed = rules
            .allow
            .iter()
            .filter_map(|r| bash_rule(r))
            .any(|c| allow_matches(c, &text));
        if !allowed {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(allow: &[&str], deny: &[&str]) -> Rules {
        Rules {
            allow: allow.iter().map(|s| s.to_string()).collect(),
            deny: deny.iter().map(|s| s.to_string()).collect(),
            ask: vec![],
        }
    }

    #[test]
    fn rule_matching() {
        assert!(allow_matches("sed:*", "sed -n 1,5p a.rs"));
        assert!(allow_matches("sed:*", "sed"));
        assert!(!allow_matches("sed:*", "sedx -n"));
        assert!(allow_matches("git diff *", "git diff HEAD"));
        assert!(allow_matches("git diff *", "git diff"));
        assert!(!allow_matches("git diff *", "git push"));
        assert!(allow_matches("npm test", "npm test"));
        assert!(!allow_matches("npm test", "npm test -- -u"));
        assert!(allow_matches("", "anything"));
        assert_eq!(bash_rule("Read"), None);
        assert_eq!(bash_rule("Bash(wc:*)"), Some("wc:*"));
    }

    #[test]
    fn own_allow_is_conservative() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        let r = rules(
            &["Bash(sed:*)", "Bash(wc:*)", "Bash(git:*)"],
            &["Bash(rm:*)"],
        );
        let ok = |line: &str, r: &Rules| own_allow(&cmdline::parse(line), p, p, r, false);
        assert!(ok("sed -n 1,20p src/lib.rs", &r));
        assert!(ok("wc -l a b && git status", &r));
        assert!(!ok("head -5 a", &r), "no allow rule for head");
        assert!(!ok("sed -n 1p /etc/passwd", &r), "absolute path");
        assert!(!ok("wc -l ../other/x", &r), "outside the project");
        assert!(!ok("wc -l ~/x", &r));
        assert!(!ok("FOO=1 wc -l a", &r), "env prefix");
        assert!(!ok("wc -l $HOME/x", &r), "variable");
        assert!(!ok("wc -l $(git ls-files)", &r), "substitution");
        let denied = rules(&["Bash(sed:*)"], &["Bash(sed -n 1p secret)"]);
        assert!(!ok("sed -n 1,2p a", &denied), "any deny on the program");
        let bare = rules(&["Bash(sed:*)"], &["Bash"]);
        assert!(!ok("sed -n 1,2p a", &bare));
        // cwd outside the project
        let other = tempfile::tempdir().unwrap();
        assert!(!own_allow(
            &cmdline::parse("wc -l a"),
            other.path(),
            p,
            &r,
            false
        ));
    }

    #[test]
    fn absolute_paths_inside_the_project_and_sed_print() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().canonicalize().unwrap();
        let r = rules(&["Bash(cd *)", "Bash(rg *)"], &[]);
        let ok = |line: &str, sed: bool| own_allow(&cmdline::parse(line), &p, &p, &r, sed);
        // Windows paths have backslashes, which the shell parser reads as escapes.
        #[cfg(unix)]
        {
            let inside = format!("cd {} && rg -n x src", p.display());
            assert!(ok(&inside, false));
        }
        assert!(!ok("cd /etc && rg -n x", false), "outside the project");
        let sed = "rg -n x src && sed -n 10,40p src/a.rs";
        assert!(!ok(sed, false), "no rule for sed");
        assert!(ok(sed, true));
        assert!(ok("sed -n '$p' a", true));
        #[cfg(unix)]
        assert!(ok(r#"rg -n "fn \w+\(" src"#, false), "regex, not a path");
        for bad in [
            "sed -n -i 1p a",
            "sed -i -n 1p a",
            "sed -n 'w out' a",
            "sed -n 1p /etc/passwd",
            "sed -n 1p ../x",
            "sed -n 's/a/b/p' a",
        ] {
            assert!(!ok(bad, true), "{bad}");
        }
        let ask = rules(&["Bash(rg *)"], &[]);
        let ask = Rules {
            ask: vec!["Bash(sed:*)".into()],
            ..ask
        };
        assert!(
            !own_allow(&cmdline::parse(sed), &p, &p, &ask, true),
            "ask rule on sed"
        );
    }

    #[test]
    fn loads_project_and_local_settings() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(".claude")).unwrap();
        std::fs::write(
            d.path().join(".claude/settings.json"),
            r#"{"permissions":{"allow":["Bash(wc:*)"],"deny":["Edit"]}}"#,
        )
        .unwrap();
        std::fs::write(
            d.path().join(".claude/settings.local.json"),
            r#"{"permissions":{"ask":["Bash(sed:*)"]}}"#,
        )
        .unwrap();
        let r = Rules::load(d.path());
        assert!(r.allow.contains(&"Bash(wc:*)".to_string()));
        assert!(r.ask.contains(&"Bash(sed:*)".to_string()));
    }
}
