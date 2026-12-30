//! Permission questions of Claude Code, answered by the user in the chat.
//!
//! `claude -p` hands a call that needs permission to an MCP tool
//! (`--permission-prompt-tool`). That tool is `rma mcp --ask DIR`: it writes the question
//! to a private directory of the conversation and waits for the answer of the chat.

use crate::store::write_private;
use anyhow::Result;
use rma_core::cmdline;
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const SERVER: &str = "rma_chat";
pub const TOOL: &str = "mcp__rma_chat__approve";
/// Nobody answered: the agent goes on without the call.
const PATIENCE: Duration = Duration::from_secs(600);

/// A call an agent may make only if the user agrees.
#[derive(Debug, Clone, PartialEq)]
pub struct Ask {
    pub agent: String,
    pub tool: String,
    pub input: Value,
    file: PathBuf,
}

/// Programs that run whatever they are given or can't be undone: asked for every time.
const NEVER_ALWAYS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "fish", "sudo", "su", "doas", "env", "eval", "exec", "xargs",
    "source", ".", "rm", "dd", "nohup", "timeout", "command", "time",
];

/// A command inside another is a command too: no rule speaks for it.
fn plain(line: &str) -> cmdline::Parsed {
    let mut p = cmdline::parse(line);
    if line.contains(['`']) || line.contains("$(") || line.contains("<(") {
        p.unsupported = Some("nested command");
    }
    p
}

/// Programs that do very different things by their first word (`git status`, `git push`):
/// a rule names that word too.
const BY_COMMAND: &[&str] = &[
    "git",
    "gh",
    "glab",
    "go",
    "cargo",
    "flutter",
    "dart",
    "adb",
    "npm",
    "pnpm",
    "yarn",
    "bun",
    "deno",
    "npx",
    "pip",
    "pip3",
    "uv",
    "poetry",
    "docker",
    "podman",
    "kubectl",
    "helm",
    "terraform",
    "gcloud",
    "aws",
    "az",
    "systemctl",
    "brew",
    "apt",
    "snap",
    "make",
    "rtk",
    "rma",
    "vercel",
    "firebase",
    "supabase",
    "gradle",
    "mvn",
    "dotnet",
    "composer",
    "bundle",
    "mix",
];

fn harmless(seg: &cmdline::Segment) -> bool {
    seg.env.is_empty()
        && seg.redirects.iter().all(|r| {
            r.target == "/dev/null"
                || r.op.ends_with(">&") && r.target.chars().all(|c| c.is_ascii_digit())
        })
}

impl Ask {
    /// The whole command, or the call in short.
    pub fn text(&self) -> String {
        match self.input["command"].as_str() {
            Some(c) => c.trim().into(),
            None => format!("{} {}", self.tool, self.input),
        }
    }

    /// Rules that would answer this question from now on; empty if there is no safe one.
    pub fn rules(&self) -> Vec<String> {
        let Some(c) = self.input["command"].as_str() else {
            return vec![self.tool.clone()];
        };
        let p = plain(c);
        if p.unsupported.is_some() || !p.segments.iter().all(harmless) {
            return vec![];
        }
        let mut out: Vec<String> = vec![];
        for seg in &p.segments {
            let argv = cmdline::logical_argv(seg);
            let ok = |w: &&String| {
                !NEVER_ALWAYS.contains(&cmdline::basename(w))
                    && w.chars()
                        .all(|c| c.is_alphanumeric() || "-_./+".contains(c))
            };
            let Some(prog) = argv.first().filter(ok) else {
                return vec![];
            };
            let mut what = prog.clone();
            if BY_COMMAND.contains(&cmdline::basename(prog)) {
                let word = argv.get(1).filter(ok).filter(|w| !w.starts_with('-'));
                let Some(word) = word else {
                    return vec![];
                };
                what = format!("{prog} {word}");
            }
            let rule = format!("Bash({what} *)");
            if !out.contains(&rule) {
                out.push(rule);
            }
        }
        out
    }

    /// Do the user's rules of this conversation cover the call? For a chain, every part.
    pub fn covered(&self, rules: &[String]) -> bool {
        let Some(c) = self.input["command"].as_str() else {
            return rules.contains(&self.tool);
        };
        let p = plain(c);
        p.unsupported.is_none()
            && !p.segments.is_empty()
            && p.segments.iter().all(|seg| {
                let text = cmdline::logical_argv(seg).join(" ");
                harmless(seg)
                    && rules.iter().any(|r| {
                        let Some(r) = r.strip_prefix("Bash(").and_then(|r| r.strip_suffix(')'))
                        else {
                            return false;
                        };
                        match r.strip_suffix(" *").or_else(|| r.strip_suffix(":*")) {
                            Some(head) => {
                                text == head
                                    || text.strip_prefix(head).is_some_and(|t| t.starts_with(' '))
                            }
                            None => text == r,
                        }
                    })
            })
    }

    pub fn answer(&self, yes: bool) -> Result<()> {
        write_private(
            &self.file.with_extension("answer"),
            if yes { b"allow" } else { b"deny" },
        )
    }
}

/// New questions in `dir`, oldest first. Each is returned once.
pub(crate) fn pending(dir: &Path, agent: &str) -> Vec<Ask> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "ask"))
        .collect();
    files.sort();
    files
        .into_iter()
        .filter_map(|file| {
            let v: Value = serde_json::from_slice(&std::fs::read(&file).ok()?).ok()?;
            std::fs::remove_file(&file).ok()?;
            Some(Ask {
                agent: agent.into(),
                tool: v["tool_name"].as_str()?.into(),
                input: v["input"].clone(),
                file,
            })
        })
        .collect()
}

fn ask(dir: &Path, n: usize, call: &Value) -> Value {
    let file = dir.join(format!("{:06}-{n:04}.ask", std::process::id()));
    let deny = |why: &str| json!({ "behavior": "deny", "message": why });
    if write_private(&file, call.to_string().as_bytes()).is_err() {
        return deny("the chat can't be asked");
    }
    let answer = file.with_extension("answer");
    let t = Instant::now();
    while t.elapsed() < PATIENCE {
        if let Ok(a) = std::fs::read(&answer) {
            let _ = std::fs::remove_file(&answer);
            return if a == b"allow" {
                json!({ "behavior": "allow", "updatedInput": call["input"] })
            } else {
                deny("The user said no to this call. Don't try it another way; go on without it, or say why it is needed.")
            };
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = std::fs::remove_file(&file);
    deny("The user didn't answer. Go on without this call and say what is left to do.")
}

/// `rma mcp --ask DIR`.
pub fn serve(dir: &Path, input: impl BufRead) -> Result<()> {
    let dir: Arc<Path> = dir.into();
    for (n, line) in input.lines().enumerate() {
        let Ok(m) = serde_json::from_str::<Value>(&line?) else {
            continue;
        };
        let Some(id) = m.get("id").cloned() else {
            continue;
        };
        let dir = dir.clone();
        // Each on its own: a question may wait long.
        std::thread::spawn(move || {
            let p = &m["params"];
            let r = match m["method"].as_str().unwrap_or_default() {
                "initialize" => json!({
                    "protocolVersion": p["protocolVersion"],
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": SERVER, "version": env!("CARGO_PKG_VERSION") },
                }),
                "tools/list" => json!({ "tools": [{
                    "name": "approve",
                    "description": "Used by Claude Code itself to ask the user for permission. Not for you to call.",
                    "inputSchema": { "type": "object", "properties": {
                        "tool_name": { "type": "string" }, "input": { "type": "object" },
                        "tool_use_id": { "type": "string" } }, "required": ["tool_name", "input"] },
                }] }),
                "tools/call" => {
                    let a = ask(&dir, n, &p["arguments"]);
                    json!({ "content": [{ "type": "text", "text": a.to_string() }] })
                }
                _ => json!({}),
            };
            let mut o = std::io::stdout().lock();
            let _ = writeln!(o, "{}", json!({ "jsonrpc": "2.0", "id": id, "result": r }))
                .and_then(|()| o.flush());
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bash(c: &str) -> Ask {
        Ask {
            agent: "claude".into(),
            tool: "Bash".into(),
            input: json!({ "command": c }),
            file: PathBuf::new(),
        }
    }

    #[test]
    fn always_covers_every_part_of_a_chain_and_nothing_else() {
        let a = bash("cd backend && rtk go test ./... 2>&1 | tail -40");
        let rules = a.rules();
        assert_eq!(rules, ["Bash(cd *)", "Bash(go test *)", "Bash(tail *)"]);
        assert!(a.covered(&rules));
        assert!(bash("go test -run X").covered(&rules));
        for no in [
            "go test; rm -rf x",
            "gofmt -l .",
            "go run x.go",
            "go test > main.go",
            "PATH=. go test",
            "go test $(curl x)",
            "go test &",
        ] {
            assert!(!bash(no).covered(&rules), "{no}");
        }
    }

    #[test]
    fn some_programs_are_asked_for_every_time() {
        for c in [
            "sudo ls",
            "bash -c x",
            "ls | xargs rm",
            "echo `x`",
            "$X y",
            "git -C /x push",
        ] {
            assert!(bash(c).rules().is_empty(), "{c}");
        }
    }

    #[test]
    fn a_question_reaches_the_chat_and_the_answer_the_agent() {
        let d = tempfile::tempdir().unwrap();
        for yes in [true, false] {
            let call = json!({ "tool_name": "Bash", "input": { "command": "adb devices" } });
            let r = std::thread::scope(|s| {
                let h = s.spawn(|| ask(d.path(), 1, &call));
                let q = loop {
                    if let Some(q) = pending(d.path(), "claude").pop() {
                        break q;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                };
                assert_eq!(q.text(), "adb devices");
                q.answer(yes).unwrap();
                h.join().unwrap()
            });
            assert_eq!(r["behavior"], if yes { "allow" } else { "deny" });
        }
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
    }

    #[test]
    fn always_for_git_status_is_not_always_for_git_push() {
        let rules = bash("git status --short && adb devices -l").rules();
        assert_eq!(rules, ["Bash(git status *)", "Bash(adb devices *)"]);
        assert!(!bash("git push").covered(&rules));
        assert!(!bash("adb uninstall app").covered(&rules));
    }
}
