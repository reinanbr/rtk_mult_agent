//! Editing Claude Code `settings.json` hook sections. Pure functions on `serde_json::Value`
//! (order-preserving), so every case is unit-tested without touching real files.
//!
//! Why we narrow RTK's entry in `--global` mode: matching hooks run in parallel and when two
//! return `updatedInput`, the last to finish wins (docs/VERIFIED_ASSUMPTIONS.md §4). Our hook
//! calls `rtk hook claude` itself, so RTK's own Bash entry is redundant and only adds a race.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

/// Events and matcher our hook is installed on (M1).
/// Tools whose calls we see: Bash (RTK chaining, cache, writers), edits (write windows),
/// Read (ledger, budgets, F1b read dedup).
/// SubagentHandback (auto mode) for F4.
pub const TOOL_MATCHER: &str = "Bash|Edit|Write|NotebookEdit|Read|SubagentHandback";

/// (event, matcher) pairs we install. `None` = no matcher (event has no tool).
pub const OUR_ENTRIES: &[(&str, Option<&str>)] = &[
    ("PreToolUse", Some(TOOL_MATCHER)),
    ("PostToolUse", Some(TOOL_MATCHER)),
    ("PostToolUseFailure", Some(TOOL_MATCHER)),
    ("PreCompact", None),
    ("SessionStart", None),
    // F5 map injection (no-op unless `map.inject` is set).
    ("SubagentStart", None),
    // F7 checkpoints (no-ops unless `checkpoint.enabled`; we never print on these, which
    // matters for UserPromptSubmit, whose stdout would be added to the context).
    ("UserPromptSubmit", None),
    ("Stop", None),
    ("SubagentStop", None),
    ("SessionEnd", None),
];

/// Words of a hook command line. Quotes group words (`"C:\Program Files\rtk\rtk.exe"`);
/// backslashes are kept as they are, since they are Windows path separators here.
fn tokens(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote = None;
    let mut started = false;
    for c in cmd.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            (None, c) => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(cur);
    }
    out
}

/// Program name: last `/` or `\` component, without a Windows `.exe`.
fn program(s: &str) -> String {
    let base = s.rsplit(['/', '\\']).next().unwrap_or(s);
    let lower = base.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
}

fn runs(cmd: &str, programs: &[&str]) -> bool {
    let t = tokens(cmd);
    t.len() >= 3
        && programs.contains(&program(&t[0]).as_str())
        && t[1] == "hook"
        && t[2] == "claude"
}

/// `rtk hook claude` (any path to `rtk`/`rtk.exe`/`rtk-oss`, quoted or not, also as
/// `command: "rtk", args: ["hook","claude"]`, see [`hook_line`]) or RTK's legacy
/// `rtk-rewrite.sh` script.
pub fn is_rtk_hook(cmd: &str) -> bool {
    runs(cmd, &["rtk", "rtk-oss"]) || cmd.contains("rtk-rewrite.sh")
}

/// `rma hook claude` / `rtk_mult_agent hook claude` (any path, `.exe` too).
pub fn is_our_hook(cmd: &str) -> bool {
    runs(cmd, &["rma", "rtk_mult_agent"])
}

/// A hook's full command line: `command`, plus its `args` array when there is one (the
/// shell-free form, e.g. `{"command": "rtk", "args": ["hook", "claude"]}`).
fn hook_line(h: &Value) -> String {
    let cmd = h.get("command").and_then(Value::as_str).unwrap_or("");
    let Some(args) = h.get("args").and_then(Value::as_array) else {
        return cmd.to_string();
    };
    let mut line = cmd.to_string();
    for a in args.iter().filter_map(Value::as_str) {
        line.push(' ');
        if a.is_empty() || a.chars().any(char::is_whitespace) {
            line.push_str(&format!("\"{a}\""));
        } else {
            line.push_str(a);
        }
    }
    line
}

/// Split a matcher made only of plain tool names joined by `|` (e.g. `Bash|Read`).
/// Returns `None` for anything else (regex, `*`, empty = all tools): we don't edit those.
fn simple_alternation(m: &str) -> Option<Vec<&str>> {
    let parts: Vec<&str> = m.split('|').collect();
    parts
        .iter()
        .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then_some(parts)
}

/// Does this matcher select the Bash tool? Conservative: unknown shapes count as "yes".
pub fn matcher_hits_bash(m: Option<&str>) -> bool {
    match m {
        None | Some("") | Some("*") => true,
        Some(m) => match simple_alternation(m) {
            Some(parts) => parts.contains(&"Bash"),
            None => true,
        },
    }
}

/// Read-only commands `rma setup --allow-reads` adds to `permissions.allow`. With them,
/// RTK returns `allow` for these calls and rma can serve them from the shared cache.
/// Left out on purpose: `find` (`-delete`, `-exec`), `git branch` (`-D`), `sed` (`-i`;
/// see `cache.allow_sed_print` for `sed -n`), `sort` (`-o`), `uniq` (output file), and
/// anything that writes. `tail -f` never ends but writes nothing.
pub const READ_ONLY_ALLOW: &[&str] = &[
    "Bash(git status *)",
    "Bash(git log *)",
    "Bash(git diff *)",
    "Bash(git show *)",
    "Bash(git ls-files *)",
    "Bash(git blame *)",
    "Bash(ls *)",
    "Bash(tree *)",
    "Bash(cat *)",
    "Bash(head *)",
    "Bash(wc *)",
    "Bash(rg *)",
    "Bash(grep *)",
    // Agents chain these with the reads above (`cd dir && rg …`, `… | jq`); RTK allows a
    // chain only when every part has a rule, so without them the chain is never cached.
    "Bash(cd *)",
    "Bash(jq *)",
    "Bash(echo *)",
    "Bash(tail *)",
    "Bash(cut *)",
    "Bash(tr *)",
    "Bash(which *)",
    "Bash(du *)",
];

/// One change made to an RTK entry, recorded so uninstall can undo it surgically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Narrowing {
    pub event: String,
    pub original_matcher: String,
    /// `None`: RTK's hook was removed from this event entirely (matcher was just `Bash`).
    pub new_matcher: Option<String>,
    pub rtk_command: String,
    /// RTK's hook object as it was (with `args`, `timeout`, …), re-added as is by
    /// uninstall. Absent in states written before v0.2.12.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtk_hook: Option<Value>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct InstallReport {
    pub changes: Vec<String>,
    pub narrowed: Vec<Narrowing>,
    pub warnings: Vec<String>,
}

fn hooks_obj(settings: &mut Value) -> Result<&mut Map<String, Value>> {
    let Some(root) = settings.as_object_mut() else {
        bail!("settings file is not a JSON object");
    };
    let hooks = root.entry("hooks").or_insert_with(|| json!({}));
    match hooks.as_object_mut() {
        Some(h) => Ok(h),
        None => bail!("`hooks` is not a JSON object"),
    }
}

fn entries<'a>(hooks: &'a mut Map<String, Value>, event: &str) -> Result<&'a mut Vec<Value>> {
    let list = hooks.entry(event).or_insert_with(|| json!([]));
    match list.as_array_mut() {
        Some(a) => Ok(a),
        None => bail!("`hooks.{event}` is not an array"),
    }
}

fn our_entry(list: &[Value]) -> Option<usize> {
    list.iter().position(|e| {
        e["hooks"]
            .as_array()
            .is_some_and(|hs| hs.iter().any(|h| is_our_hook(&hook_line(h))))
    })
}

/// Add our hook entries (idempotent). With `narrow_rtk`, also take Bash out of RTK's
/// PreToolUse entries in the same file.
pub fn install(settings: &mut Value, our_cmd: &str, narrow_rtk: bool) -> Result<InstallReport> {
    let mut report = InstallReport::default();
    let hooks = hooks_obj(settings)?;

    for (event, matcher) in OUR_ENTRIES {
        let list = entries(hooks, event)?;
        if let Some(i) = our_entry(list) {
            // Upgrade an entry written by an older version (e.g. M1's plain "Bash").
            let current = list[i]
                .get("matcher")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let only_ours = list[i]["hooks"].as_array().is_some_and(|h| h.len() == 1);
            if current.as_deref() != *matcher && only_ours {
                match matcher {
                    Some(m) => list[i]["matcher"] = json!(m),
                    None => {
                        if let Some(o) = list[i].as_object_mut() {
                            o.remove("matcher");
                        }
                    }
                }
                report
                    .changes
                    .push(format!("update {event} matcher {current:?} → {matcher:?}"));
            }
            continue;
        }
        let mut entry = json!({ "hooks": [{ "type": "command", "command": our_cmd }] });
        if let Some(m) = matcher {
            entry["matcher"] = json!(m);
        }
        list.push(entry);
        report.changes.push(format!(
            "add {event} [{}] → {our_cmd}",
            matcher.unwrap_or("*")
        ));
    }

    if narrow_rtk {
        let list = entries(hooks, "PreToolUse")?;
        let mut i = 0;
        while i < list.len() {
            let matcher = list[i]
                .get("matcher")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let rtk_idx = list[i]["hooks"]
                .as_array()
                .and_then(|hs| hs.iter().position(|h| is_rtk_hook(&hook_line(h))));
            let Some(rtk_idx) = rtk_idx else {
                i += 1;
                continue;
            };
            if !matcher_hits_bash(matcher.as_deref()) {
                i += 1;
                continue;
            }
            let m = matcher.clone().unwrap_or_default();
            let Some(parts) = simple_alternation(&m) else {
                report.warnings.push(format!(
                    "PreToolUse entry with matcher {m:?} runs RTK on Bash but is not a plain `A|B` list; \
                     left unchanged. Edit it by hand to remove Bash, or both hooks will race."
                ));
                i += 1;
                continue;
            };
            let rest: Vec<&str> = parts.into_iter().filter(|p| *p != "Bash").collect();
            let new_matcher = (!rest.is_empty()).then(|| rest.join("|"));
            let entry_hooks = list[i]["hooks"].as_array().cloned().unwrap_or_default();
            let rtk_hook = entry_hooks[rtk_idx].clone();
            let rtk_command = hook_line(&rtk_hook);
            if entry_hooks.len() == 1 {
                // The entry is RTK's alone: change its matcher, or drop it.
                match &new_matcher {
                    Some(nm) => {
                        list[i]["matcher"] = json!(nm);
                        i += 1;
                    }
                    None => {
                        list.remove(i);
                    }
                }
            } else {
                // Shared entry: take RTK out, give it its own narrowed entry right after.
                let mut others = entry_hooks;
                others.remove(rtk_idx);
                list[i]["hooks"] = Value::Array(others);
                i += 1;
                if let Some(nm) = &new_matcher {
                    list.insert(i, json!({ "matcher": nm, "hooks": [rtk_hook.clone()] }));
                    i += 1;
                }
            }
            report.changes.push(match &new_matcher {
                Some(nm) => format!("narrow RTK PreToolUse matcher {m:?} → {nm:?} ({rtk_command})"),
                None => format!("remove RTK PreToolUse [{m}] ({rtk_command}); rma calls it itself"),
            });
            report.narrowed.push(Narrowing {
                event: "PreToolUse".into(),
                original_matcher: m,
                new_matcher,
                rtk_command,
                rtk_hook: Some(rtk_hook),
            });
        }
    }
    prune_empty(hooks);
    Ok(report)
}

/// Remove our entries and undo recorded narrowings. Used when the file changed since we
/// wrote it, so a byte-exact restore would lose the user's edits.
pub fn uninstall(settings: &mut Value, narrowed: &[Narrowing]) -> Result<Vec<String>> {
    let mut changes = Vec::new();
    let hooks = hooks_obj(settings)?;
    for (event, list) in hooks.iter_mut() {
        let Some(list) = list.as_array_mut() else {
            continue;
        };
        list.retain_mut(|e| {
            let Some(hs) = e.get_mut("hooks").and_then(Value::as_array_mut) else {
                return true;
            };
            let before = hs.len();
            hs.retain(|h| !is_our_hook(&hook_line(h)));
            if hs.len() != before {
                changes.push(format!("remove rma hook from {event}"));
            }
            !hs.is_empty()
        });
    }
    for n in narrowed {
        let list = entries(hooks, &n.event)?;
        let rtk_entry = list.iter_mut().find(|e| {
            e.get("matcher").and_then(Value::as_str) == n.new_matcher.as_deref()
                && e["hooks"]
                    .as_array()
                    .is_some_and(|hs| hs.iter().any(|h| hook_line(h) == n.rtk_command))
        });
        match (rtk_entry, &n.new_matcher) {
            (Some(e), Some(_)) => {
                e["matcher"] = json!(n.original_matcher);
                changes.push(format!(
                    "restore RTK {} matcher {:?}",
                    n.event, n.original_matcher
                ));
            }
            _ => {
                let already = list.iter().any(|e| {
                    e.get("matcher").and_then(Value::as_str) == Some(n.original_matcher.as_str())
                        && e["hooks"]
                            .as_array()
                            .is_some_and(|hs| hs.iter().any(|h| hook_line(h) == n.rtk_command))
                });
                if !already {
                    let hook = n
                        .rtk_hook
                        .clone()
                        .unwrap_or_else(|| json!({ "type": "command", "command": n.rtk_command }));
                    list.push(json!({
                        "matcher": n.original_matcher,
                        "hooks": [hook]
                    }));
                    changes.push(format!(
                        "re-add RTK {} [{}] → {}",
                        n.event, n.original_matcher, n.rtk_command
                    ));
                }
            }
        }
    }
    prune_empty(hooks);
    Ok(changes)
}

/// Append the `rules` missing from `permissions.allow` (existing order kept, no
/// duplicates). Returns the rules added.
pub fn add_allow(settings: &mut Value, rules: &[&str]) -> Result<Vec<String>> {
    let Some(root) = settings.as_object_mut() else {
        bail!("settings file is not a JSON object");
    };
    let Some(perms) = root
        .entry("permissions")
        .or_insert_with(|| json!({}))
        .as_object_mut()
    else {
        bail!("`permissions` is not a JSON object");
    };
    let Some(allow) = perms
        .entry("allow")
        .or_insert_with(|| json!([]))
        .as_array_mut()
    else {
        bail!("`permissions.allow` is not an array");
    };
    let mut added = Vec::new();
    for r in rules {
        if !allow.iter().any(|v| v.as_str() == Some(r)) {
            allow.push(json!(r));
            added.push(r.to_string());
        }
    }
    Ok(added)
}

/// Remove `rules` from `permissions.allow`; drop `allow` / `permissions` if that leaves
/// them empty. Returns one change line per rule removed.
pub fn remove_allow(settings: &mut Value, rules: &[String]) -> Vec<String> {
    let Some(perms) = settings
        .get_mut("permissions")
        .and_then(Value::as_object_mut)
    else {
        return vec![];
    };
    let Some(allow) = perms.get_mut("allow").and_then(Value::as_array_mut) else {
        return vec![];
    };
    let mut changes = Vec::new();
    allow.retain(|v| match v.as_str() {
        Some(r) if rules.iter().any(|x| x == r) => {
            changes.push(format!("remove allow rule {r}"));
            false
        }
        _ => true,
    });
    if allow.is_empty() && !changes.is_empty() {
        perms.remove("allow");
        if perms.is_empty() {
            settings.as_object_mut().map(|o| o.remove("permissions"));
        }
    }
    changes
}

fn prune_empty(hooks: &mut Map<String, Value>) {
    hooks.retain(|_, v| !v.as_array().is_some_and(Vec::is_empty));
}

/// Every PreToolUse hook command that runs on Bash in this settings value.
pub fn bash_pre_hooks(settings: &Value) -> Vec<String> {
    settings["hooks"]["PreToolUse"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| matcher_hits_bash(e.get("matcher").and_then(Value::as_str)))
        .flat_map(|e| e["hooks"].as_array().cloned().unwrap_or_default())
        .map(|h| hook_line(&h))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RMA: &str = "/opt/bin/rma hook claude";

    #[test]
    fn add_allow_appends_missing_rules_in_order() {
        let mut v = json!({"permissions": {"allow": ["Bash(git add *)", "Bash(rg *)"], "deny": ["Bash(rm *)"]}});
        let added = add_allow(&mut v, &["Bash(ls *)", "Bash(rg *)", "Bash(cat *)"]).unwrap();
        assert_eq!(added, ["Bash(ls *)", "Bash(cat *)"]);
        assert_eq!(
            v["permissions"]["allow"],
            json!(["Bash(git add *)", "Bash(rg *)", "Bash(ls *)", "Bash(cat *)"])
        );
        assert_eq!(v["permissions"]["deny"], json!(["Bash(rm *)"]));
        assert!(
            add_allow(&mut v, &["Bash(ls *)"]).unwrap().is_empty(),
            "idempotent"
        );
    }

    #[test]
    fn remove_allow_takes_out_only_ours_and_prunes_empties() {
        let mut v = json!({"model": "opus"});
        let added = add_allow(&mut v, READ_ONLY_ALLOW).unwrap();
        assert_eq!(added.len(), READ_ONLY_ALLOW.len());
        assert_eq!(remove_allow(&mut v, &added).len(), added.len());
        assert_eq!(v, json!({"model": "opus"}));

        let mut v = json!({"permissions": {"allow": ["Bash(git add *)"]}});
        let added = add_allow(&mut v, &["Bash(ls *)"]).unwrap();
        remove_allow(&mut v, &added);
        assert_eq!(v, json!({"permissions": {"allow": ["Bash(git add *)"]}}));
    }

    #[test]
    fn add_allow_rejects_a_malformed_permissions_value() {
        let mut v = json!({"permissions": {"allow": "Bash(ls *)"}});
        assert!(add_allow(&mut v, &["Bash(ls *)"]).is_err());
    }

    #[test]
    fn read_only_allow_list_has_no_writers() {
        for bad in [
            "find",
            "git branch",
            "sed",
            "sort",
            "uniq",
            "rm",
            "git checkout",
        ] {
            assert!(
                !READ_ONLY_ALLOW
                    .iter()
                    .any(|r| r.starts_with(&format!("Bash({bad} "))),
                "{bad}"
            );
        }
    }

    fn user_settings() -> Value {
        // Shape of the author's real global settings (other keys must survive untouched).
        serde_json::from_str(
            r#"{
              "permissions": {"allow": ["Bash(git status)"]},
              "model": "opus",
              "hooks": {"PreToolUse": [{"matcher": "Bash|Read", "hooks": [{"type": "command", "command": "rtk hook claude"}]}]},
              "enabledPlugins": {"x": true}
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn recognizes_hook_commands() {
        assert!(is_rtk_hook("rtk hook claude"));
        assert!(is_rtk_hook("/home/u/.local/bin/rtk hook claude"));
        assert!(is_rtk_hook("~/.claude/hooks/rtk-rewrite.sh"));
        assert!(!is_rtk_hook("rtk gain"));
        assert!(is_our_hook("rma hook claude"));
        assert!(is_our_hook("/x/rtk_mult_agent hook claude"));
        assert!(!is_our_hook("rtk hook claude"));
    }

    /// Forms RTK may register its hook in (rtk-ai/rtk PRs #2577, #3483): if we miss one,
    /// `rma init --global` leaves RTK on Bash and the two rewriters race.
    #[test]
    fn recognizes_rtk_hook_forms_from_upstream_prs() {
        for line in [
            "/opt/homebrew/bin/rtk hook claude",
            r#""C:\Program Files\rtk\rtk.exe" hook claude"#,
            r"C:\Users\u\.local\bin\RTK.EXE hook claude",
            "'/path with space/rtk' hook claude",
            "rtk-oss hook claude",
        ] {
            assert!(is_rtk_hook(line), "{line}");
        }
        assert!(!is_rtk_hook(r#""C:\x\rtk.exe" hook gemini"#));
        assert!(!is_rtk_hook("rtk"));
        let args_form = json!({"type": "command", "command": "rtk", "args": ["hook", "claude"]});
        assert!(is_rtk_hook(&hook_line(&args_form)));
        assert!(is_our_hook(r"C:\bin\rma.exe hook claude"));
    }

    #[test]
    fn args_form_rtk_entry_is_narrowed_and_restored_as_it_was() {
        let rtk =
            json!({"type": "command", "command": "rtk", "args": ["hook", "claude"], "timeout": 10});
        let mut s = json!({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [rtk.clone()]}]}});
        let original = s.clone();
        let r = install(&mut s, RMA, true).unwrap();
        assert_eq!(
            bash_pre_hooks(&s),
            vec![RMA.to_string()],
            "RTK no longer on Bash"
        );
        assert_eq!(r.narrowed[0].rtk_hook.as_ref(), Some(&rtk));
        // Surgical uninstall (the file changed since): RTK's object comes back whole.
        uninstall(&mut s, &r.narrowed).unwrap();
        assert_eq!(s, original);
        // A state written before `rtk_hook` existed still deserializes.
        let old: Narrowing = serde_json::from_value(json!({
            "event": "PreToolUse", "original_matcher": "Bash", "new_matcher": null,
            "rtk_command": "rtk hook claude"
        }))
        .unwrap();
        assert_eq!(old.rtk_hook, None);
    }

    #[test]
    fn matcher_bash_detection_is_conservative() {
        assert!(matcher_hits_bash(None));
        assert!(matcher_hits_bash(Some("*")));
        assert!(matcher_hits_bash(Some("Bash|Read")));
        assert!(matcher_hits_bash(Some("^Bash$"))); // regex: assume yes
        assert!(!matcher_hits_bash(Some("Read")));
        assert!(!matcher_hits_bash(Some("Edit|Write")));
    }

    #[test]
    fn global_install_narrows_rtk_and_keeps_other_keys_in_order() {
        let mut s = user_settings();
        let r = install(&mut s, RMA, true).unwrap();
        let keys: Vec<_> = s.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["permissions", "model", "hooks", "enabledPlugins"]);
        let pre = s["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre[0]["matcher"], "Read");
        assert_eq!(pre[0]["hooks"][0]["command"], "rtk hook claude");
        assert_eq!(pre[1]["matcher"], TOOL_MATCHER);
        assert_eq!(pre[1]["hooks"][0]["command"], RMA);
        assert_eq!(s["hooks"]["PreCompact"][0]["hooks"][0]["command"], RMA);
        assert!(s["hooks"]["SessionStart"][0].get("matcher").is_none());
        assert!(s["hooks"]["PostToolUse"].is_array());
        assert!(s["hooks"]["PostToolUseFailure"].is_array());
        assert_eq!(r.narrowed.len(), 1);
        assert_eq!(bash_pre_hooks(&s), vec![RMA.to_string()]);
    }

    #[test]
    fn install_upgrades_m1_bash_only_entry() {
        let mut s = json!({"hooks": {"PreToolUse": [
            {"matcher": "Bash", "hooks": [{"type": "command", "command": RMA}]}
        ]}});
        let r = install(&mut s, RMA, false).unwrap();
        let pre = s["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 1);
        assert_eq!(pre[0]["matcher"], TOOL_MATCHER);
        assert!(r.changes.iter().any(|c| c.starts_with("update PreToolUse")));
    }

    #[test]
    fn install_is_idempotent() {
        let mut s = user_settings();
        install(&mut s, RMA, true).unwrap();
        let once = s.clone();
        let r = install(&mut s, RMA, true).unwrap();
        assert_eq!(s, once);
        assert!(r.changes.is_empty());
    }

    #[test]
    fn project_install_leaves_rtk_alone() {
        let mut s = user_settings();
        let r = install(&mut s, RMA, false).unwrap();
        assert!(r.narrowed.is_empty());
        assert_eq!(s["hooks"]["PreToolUse"][0]["matcher"], "Bash|Read");
    }

    #[test]
    fn install_into_empty_file() {
        let mut s = json!({});
        install(&mut s, RMA, true).unwrap();
        assert_eq!(s["hooks"]["PreToolUse"][0]["hooks"][0]["command"], RMA);
    }

    #[test]
    fn bash_only_rtk_entry_is_removed_and_restored() {
        let mut s = json!({"hooks": {"PreToolUse": [
            {"matcher": "Bash", "hooks": [{"type": "command", "command": "rtk hook claude"}]}
        ]}});
        let original = s.clone();
        let r = install(&mut s, RMA, true).unwrap();
        assert_eq!(bash_pre_hooks(&s), vec![RMA.to_string()]);
        assert_eq!(r.narrowed[0].new_matcher, None);
        uninstall(&mut s, &r.narrowed).unwrap();
        assert_eq!(s, original);
    }

    #[test]
    fn shared_entry_is_split_and_other_hooks_survive() {
        let mut s = json!({"hooks": {"PreToolUse": [
            {"matcher": "Bash|Read", "hooks": [
                {"type": "command", "command": "my-guard.sh"},
                {"type": "command", "command": "rtk hook claude"}
            ]}
        ]}});
        let r = install(&mut s, RMA, true).unwrap();
        let pre = s["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre[0]["matcher"], "Bash|Read");
        assert_eq!(pre[0]["hooks"].as_array().unwrap().len(), 1);
        assert_eq!(pre[0]["hooks"][0]["command"], "my-guard.sh");
        assert_eq!(pre[1]["matcher"], "Read");
        assert_eq!(pre[1]["hooks"][0]["command"], "rtk hook claude");
        assert_eq!(r.narrowed.len(), 1);
    }

    #[test]
    fn regex_matcher_is_not_edited_but_warned() {
        let mut s = json!({"hooks": {"PreToolUse": [
            {"matcher": "^(Bash|Read)$", "hooks": [{"type": "command", "command": "rtk hook claude"}]}
        ]}});
        let r = install(&mut s, RMA, true).unwrap();
        assert_eq!(s["hooks"]["PreToolUse"][0]["matcher"], "^(Bash|Read)$");
        assert_eq!(r.warnings.len(), 1);
        assert!(r.narrowed.is_empty());
    }

    #[test]
    fn surgical_uninstall_restores_rtk_and_keeps_user_edits() {
        let original = user_settings();
        let mut s = original.clone();
        let r = install(&mut s, RMA, true).unwrap();
        // The user edits the file after install.
        s["model"] = json!("sonnet");
        uninstall(&mut s, &r.narrowed).unwrap();
        let mut expected = original;
        expected["model"] = json!("sonnet");
        assert_eq!(s, expected);
    }

    #[test]
    fn non_object_settings_are_rejected() {
        assert!(install(&mut json!([]), RMA, true).is_err());
        assert!(install(&mut json!({"hooks": []}), RMA, true).is_err());
    }
}
