//! The hook in Codex CLI (0.180 and later). Codex reads Claude Code's hook protocol from
//! `~/.codex/hooks.json`: the same `PreToolUse` payload (`tool_name: "Bash"`,
//! `tool_input.command`) and the same `hookSpecificOutput.updatedInput` answer. It runs a
//! hook only once it is trusted, which its app-server records in its config.toml
//! (`hooks.state`); rma asks the app-server, as Codex's own TUI does, instead of computing
//! Codex's hashes itself.

use crate::install::{our_bin, Plan};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Events rma takes part in under Codex: commands only (Codex has no Read tool).
const EVENTS: [&str; 2] = ["PreToolUse", "PostToolUse"];
const MATCHER: &str = "Bash";

pub fn home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(".codex")
        })
}

pub fn hooks_file() -> PathBuf {
    home().join("hooks.json")
}

pub fn our_command() -> String {
    format!("{} hook codex", our_bin().display())
}

/// Whether Codex is installed here.
pub fn present() -> bool {
    Command::new("codex")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// `rma hook codex`, at any path.
pub fn is_ours(cmd: &str) -> bool {
    let words: Vec<&str> = cmd.split_whitespace().collect();
    words.windows(3).any(|w| {
        let prog = w[0].trim_matches(['"', '\'']);
        let prog = prog.rsplit(['/', '\\']).next().unwrap_or(prog);
        let prog = prog.strip_suffix(".exe").unwrap_or(prog);
        matches!(prog, "rma" | "rtk_mult_agent") && w[1] == "hook" && w[2] == "codex"
    })
}

fn groups<'a>(v: &'a mut Value, event: &str) -> Result<&'a mut Vec<Value>> {
    if !v.is_object() {
        bail!("not a JSON object");
    }
    let hooks = v
        .as_object_mut()
        .context("not a JSON object")?
        .entry("hooks")
        .or_insert_with(|| json!({}));
    let hooks = hooks.as_object_mut().context("`hooks` is not an object")?;
    hooks
        .entry(event)
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .with_context(|| format!("`hooks.{event}` is not a list"))
}

fn commands(group: &Value) -> impl Iterator<Item = &str> {
    group["hooks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| h["command"].as_str())
}

/// Put rma's entries in `v` (a hooks.json), leaving the others alone. What changed.
pub fn add(v: &mut Value, cmd: &str) -> Result<Vec<String>> {
    let mut changes = vec![];
    for event in EVENTS {
        let list = groups(v, event)?;
        let ours: Vec<usize> = (0..list.len())
            .filter(|&i| commands(&list[i]).any(is_ours))
            .collect();
        let entry = json!({"matcher": MATCHER, "hooks": [{"type": "command", "command": cmd}]});
        match ours.as_slice() {
            [i] if list[*i] == entry => {}
            [i, ..] => {
                // An older path to rma: the same entry, pointing at this one.
                let i = *i;
                for j in ours.iter().skip(1).rev() {
                    list.remove(*j);
                }
                list[i] = entry;
                changes.push(format!("update {event} [{MATCHER}] → {cmd}"));
            }
            [] => {
                list.push(entry);
                changes.push(format!("add {event} [{MATCHER}] → {cmd}"));
            }
        }
    }
    Ok(changes)
}

/// Take rma's entries out of `v`. What changed.
pub fn remove(v: &mut Value) -> Vec<String> {
    let mut changes = vec![];
    let Some(hooks) = v.get_mut("hooks").and_then(Value::as_object_mut) else {
        return changes;
    };
    for event in EVENTS {
        let Some(list) = hooks.get_mut(event).and_then(Value::as_array_mut) else {
            continue;
        };
        let before = list.len();
        list.retain(|g| !commands(g).any(is_ours));
        if list.len() < before {
            changes.push(format!("remove {event} [{MATCHER}] rma hook"));
        }
        if list.is_empty() {
            hooks.remove(event);
        }
    }
    changes
}

fn read(path: &Path) -> Result<(Option<String>, Value)> {
    match std::fs::read_to_string(path) {
        Ok(t) => {
            let v = serde_json::from_str(&t)
                .with_context(|| format!("{} is not valid JSON", path.display()))?;
            Ok((Some(t), v))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((None, json!({}))),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

fn write(path: &Path, v: &Value) -> Result<String> {
    let text = serde_json::to_string_pretty(v)? + "\n";
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("json.rma-tmp");
    std::fs::write(&tmp, &text)?;
    std::fs::rename(&tmp, path)?;
    Ok(text)
}

/// The file as it was before rma first wrote it, kept once.
fn backup(original: Option<&str>) -> Result<()> {
    let dir = rma_core::paths::backups_dir();
    let b = dir.join("codex-hooks.json.orig");
    if b.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(&dir)?;
    // An empty backup: there was no file.
    std::fs::write(b, original.unwrap_or_default())?;
    Ok(())
}

/// Add the hook to Codex and have Codex trust it.
pub fn install(dry_run: bool) -> Result<Plan> {
    let path = hooks_file();
    let (original, mut v) = read(&path)?;
    let mut changes = add(&mut v, &our_command())?;
    let mut warnings = vec![];
    let mut new_content = None;
    if !dry_run {
        if !changes.is_empty() {
            backup(original.as_deref())?;
            new_content = Some(write(&path, &v)?);
        }
        match trust(&path) {
            Ok(n) if n > 0 => changes.push(format!(
                "trust {n} entr{} (Codex records it in {})",
                if n == 1 { "y" } else { "ies" },
                home().join("config.toml").display()
            )),
            Ok(_) => {}
            Err(e) => warnings.push(format!(
                "Codex runs a hook only once trusted, and rma could not record that: {e:#}. \
                 Open `codex`, then /hooks, and trust the two rma entries"
            )),
        }
    }
    Ok(Plan {
        path,
        changes,
        warnings,
        new_content,
    })
}

pub fn uninstall(dry_run: bool) -> Result<Plan> {
    let path = hooks_file();
    let (_, mut v) = read(&path)?;
    let changes = remove(&mut v);
    if !dry_run && !changes.is_empty() {
        let empty = v
            .get("hooks")
            .and_then(Value::as_object)
            .is_none_or(|h| h.is_empty())
            && v.as_object().is_some_and(|o| o.len() <= 1);
        let created =
            std::fs::read_to_string(rma_core::paths::backups_dir().join("codex-hooks.json.orig"))
                .is_ok_and(|t| t.is_empty());
        if empty && created {
            std::fs::remove_file(&path)?;
        } else {
            write(&path, &v)?;
        }
    }
    Ok(Plan {
        path,
        changes,
        warnings: vec![],
        new_content: None,
    })
}

/// Talks to `codex app-server` over stdio, a JSON-RPC message per line.
struct AppServer {
    child: std::process::Child,
    lines: mpsc::Receiver<String>,
    next: u64,
}

impl AppServer {
    fn start(cwd: &Path) -> Result<Self> {
        let mut child = Command::new("codex")
            .arg("app-server")
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("cannot start `codex app-server`")?;
        let out = child.stdout.take().context("no stdout")?;
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for l in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(l).is_err() {
                    break;
                }
            }
        });
        let mut s = Self {
            child,
            lines,
            next: 0,
        };
        s.call(
            "initialize",
            json!({"clientInfo": {"name": "rma", "version": env!("CARGO_PKG_VERSION")}}),
        )?;
        s.send(&json!({"jsonrpc": "2.0", "method": "initialized"}))?;
        Ok(s)
    }

    fn send(&mut self, v: &Value) -> Result<()> {
        let stdin = self.child.stdin.as_mut().context("no stdin")?;
        writeln!(stdin, "{v}")?;
        stdin.flush()?;
        Ok(())
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        loop {
            let l = self
                .lines
                .recv_timeout(Duration::from_secs(30))
                .with_context(|| format!("no answer from codex app-server to {method}"))?;
            let Ok(m) = serde_json::from_str::<Value>(&l) else {
                continue;
            };
            if m["id"] != id {
                continue;
            }
            if let Some(e) = m.get("error") {
                bail!("{method}: {}", e["message"].as_str().unwrap_or("error"));
            }
            return Ok(m["result"].clone());
        }
    }

    /// rma's hooks as Codex lists them: key, hash, trust.
    fn ours(&mut self, cwd: &Path) -> Result<Vec<(String, String, String)>> {
        let r = self.call("hooks/list", json!({"cwds": [cwd]}))?;
        Ok(r["data"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|d| d["hooks"].as_array().into_iter().flatten())
            .filter(|h| h["command"].as_str().is_some_and(is_ours))
            .map(|h| {
                let s = |k: &str| h[k].as_str().unwrap_or_default().to_string();
                (s("key"), s("currentHash"), s("trustStatus"))
            })
            .collect())
    }
}

impl Drop for AppServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn cwd_for(hooks: &Path) -> PathBuf {
    hooks
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Have Codex trust rma's hooks that it doesn't yet. How many it now trusts anew.
pub fn trust(hooks: &Path) -> Result<usize> {
    let cwd = cwd_for(hooks);
    let mut s = AppServer::start(&cwd)?;
    let untrusted: serde_json::Map<String, Value> = s
        .ours(&cwd)?
        .into_iter()
        .filter(|(_, _, t)| t != "trusted" && t != "managed")
        .map(|(k, h, _)| (k, json!({"trusted_hash": h})))
        .collect();
    if untrusted.is_empty() {
        return Ok(0);
    }
    let n = untrusted.len();
    s.call(
        "config/batchWrite",
        json!({
            "edits": [{"keyPath": "hooks.state", "value": untrusted, "mergeStrategy": "upsert"}],
            "reloadUserConfig": true
        }),
    )?;
    let left = s
        .ours(&cwd)?
        .into_iter()
        .filter(|(_, _, t)| t != "trusted")
        .count();
    if left > 0 {
        bail!(
            "{left} entr{} still not trusted",
            if left == 1 { "y" } else { "ies" }
        );
    }
    Ok(n)
}

/// For `rma doctor`: whether the hook is in hooks.json, and Codex's word on trusting it.
pub fn status() -> (bool, Result<Vec<String>>) {
    let path = hooks_file();
    let installed = read(&path).is_ok_and(|(_, v)| {
        EVENTS.iter().all(|e| {
            v["hooks"][e]
                .as_array()
                .is_some_and(|l| l.iter().any(|g| commands(g).any(is_ours)))
        })
    });
    if !installed {
        return (false, Ok(vec![]));
    }
    let cwd = cwd_for(&path);
    let trust = AppServer::start(&cwd)
        .and_then(|mut s| s.ours(&cwd))
        .map(|l| l.into_iter().map(|(_, _, t)| t).collect());
    (true, trust)
}

/// A Codex hook payload as rma's hook reads it: Codex sends no agent type, so its calls
/// carry "codex" and show apart from Claude Code's in `rma gain`.
pub fn tag(input: &[u8]) -> Vec<u8> {
    let Ok(mut v) = serde_json::from_slice::<Value>(input) else {
        return input.to_vec();
    };
    if let Some(o) = v.as_object_mut() {
        if o.get("agent_type").is_none_or(Value::is_null) {
            o.insert("agent_type".into(), json!("codex"));
        }
    }
    serde_json::to_vec(&v).unwrap_or_else(|_| input.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rmas_entries_go_in_and_out_leaving_the_others() {
        let mut v = json!({"hooks": {"PreToolUse": [
            {"matcher": "Bash", "hooks": [{"type": "command", "command": "/usr/bin/mine"}]},
            {"matcher": "Bash", "hooks": [{"type": "command", "command": "/old/rma hook codex"}]}
        ]}, "other": 1});
        let c = add(&mut v, "/new/rma hook codex").unwrap();
        assert_eq!(c.len(), 2, "{c:?}");
        assert_eq!(v["hooks"]["PreToolUse"].as_array().unwrap().len(), 2);
        assert_eq!(
            v["hooks"]["PreToolUse"][1]["hooks"][0]["command"],
            "/new/rma hook codex"
        );
        assert_eq!(v["hooks"]["PostToolUse"][0]["matcher"], "Bash");
        assert!(add(&mut v, "/new/rma hook codex").unwrap().is_empty());
        assert_eq!(remove(&mut v).len(), 2);
        assert_eq!(
            v,
            json!({"hooks": {"PreToolUse": [
                {"matcher": "Bash", "hooks": [{"type": "command", "command": "/usr/bin/mine"}]}
            ]}, "other": 1})
        );
        assert!(is_ours("\"/a b/rma.exe\" hook codex"));
        assert!(!is_ours("/x/rma hook claude"));
        assert!(add(&mut json!([]), "x").is_err());
    }

    #[test]
    fn codex_calls_are_told_apart() {
        let t: Value = serde_json::from_slice(&tag(br#"{"tool_name":"Bash"}"#)).unwrap();
        assert_eq!(t["agent_type"], "codex");
        let t: Value = serde_json::from_slice(&tag(br#"{"agent_type":"x"}"#)).unwrap();
        assert_eq!(t["agent_type"], "x");
        assert_eq!(tag(b"not json"), b"not json");
    }
}
