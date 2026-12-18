//! `rtk_mult_agent mcp`: a small stdio MCP server (JSON-RPC 2.0, one message per line),
//! written from scratch. It is a thin client of `rmad` plus local helpers.
//!
//! Identity: Claude Code shares one MCP connection between the main agent and its
//! subagents, so the server can't tell who is calling. Tools are therefore scoped to the
//! project (repo) and never return per-agent private data (e.g. cache entries that looked
//! like they contained secrets).
//!
//! Tools: `rma_map`, `rma_deps_map` (M7), `rma_board_post`, `rma_board_query`, `rma_handoff`, `rma_recall`,
//! `rma_budget`, `rma_bulk_read` (shared cache in front of `rtk bulk-read`).

pub mod peers;

use rma_core::protocol::{
    b64, unb64, BoardEntry, BoardPost, BoardQuery, CacheBegin, CacheEnd, CacheReply, Op,
};
use rma_core::Config;
use serde_json::{json, Value};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

pub const SERVER_NAME: &str = "rtk_mult_agent";
const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
/// Claude Code's default MAX_MCP_OUTPUT_TOKENS is 25k; stay well under it.
const MAX_TEXT: usize = 80_000;
const MCP_AGENT: &str = "mcp";

const INSTRUCTIONS: &str = "rtk_mult_agent: shared state for agents working in this repo. \
rma_map = compact file map (use before listing directories). rma_deps_map = repos this \
one depends on and their public API (use before reading a dependency's sources). rma_board_post/query = share \
and look up findings with other agents (secrets are redacted). rma_handoff = format a short \
final report. rma_bulk_read = `rtk bulk-read` with a shared cache. rma_recall = full output \
of a cached command. rma_budget = tool-output spend per agent.";

pub struct Server {
    pub cfg: Config,
    /// Project dir (`$CLAUDE_PROJECT_DIR` or the server's cwd).
    pub project: PathBuf,
}

fn text_result(text: impl Into<String>, is_error: bool) -> Value {
    let mut text = text.into();
    if text.len() > MAX_TEXT {
        let mut cut = MAX_TEXT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n[rma: output truncated for MCP]");
    }
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

fn tools() -> Value {
    let s = |props: Value, req: &[&str]| json!({ "type": "object", "properties": props, "required": req });
    let list =
        |d: &str| json!({ "type": "array", "items": { "type": "string" }, "description": d });
    json!([
        { "name": "rma_map", "description": "Compact map of the repo's files (ignored files excluded). Use it to choose files instead of running ls/find/tree.",
          "inputSchema": s(json!({ "max_chars": { "type": "integer", "description": "default from config (9000)" } }), &[]) },
        { "name": "rma_deps_map", "description": "Without name: the other local repos this repo depends on (Cargo path/git deps, go.mod replace, package.json file:/link:/workspace:, configured). With name: that repo's public API (items and file:line), shared with every session.",
          "inputSchema": s(json!({ "name": { "type": "string", "description": "a related repo's name or directory name" }, "max_chars": { "type": "integer", "description": "default from config (9000)" } }), &[]) },
        { "name": "rma_board_post", "description": "Share a finding with the other agents working in this repo (secret-like values are redacted).",
          "inputSchema": s(json!({ "topic": { "type": "string" }, "text": { "type": "string" } }), &["topic", "text"]) },
        { "name": "rma_board_query", "description": "Findings other agents posted in this repo, newest first.",
          "inputSchema": s(json!({ "topic": { "type": "string" }, "contains": { "type": "string" }, "limit": { "type": "integer" } }), &[]) },
        { "name": "rma_handoff", "description": "Format a short final report (subagents: return the result as your final message). Also posted to the board under topic 'handoff'.",
          "inputSchema": s(json!({ "summary": { "type": "string" }, "files_touched": list("paths"), "decisions": list(""), "open_issues": list(""), "next_steps": list("") }), &["summary"]) },
        { "name": "rma_recall", "description": "Full output of a cached command, by the entry id shown in an rma 'unchanged' notice.",
          "inputSchema": s(json!({ "entry_id": { "type": "integer" } }), &["entry_id"]) },
        { "name": "rma_budget", "description": "Estimated tool-output tokens received per agent in the latest session, against the configured budgets.",
          "inputSchema": s(json!({}), &[]) },
        { "name": "rma_bulk_read", "description": "Run `rtk bulk-read --question Q <paths>` with a cache shared by all agents (re-runs when any file changes).",
          "inputSchema": s(json!({ "question": { "type": "string" }, "paths": list("files to read") }), &["question", "paths"]) },
    ])
}

fn arg_str<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

fn arg_list(a: &Value, k: &str) -> Vec<String> {
    a.get(k)
        .and_then(Value::as_array)
        .map(|v| {
            v.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

fn which(bin: &str) -> Option<PathBuf> {
    if bin.contains('/') {
        return Some(PathBuf::from(bin));
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(bin))
        .find(|p| p.is_file())
}

impl Server {
    pub fn new(cfg: Config) -> Self {
        let project = std::env::var_os("CLAUDE_PROJECT_DIR")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        Self { cfg, project }
    }

    /// Repo key used by the board and the cache: canonical repo root, else project dir.
    fn repo(&self) -> PathBuf {
        let root = rma_core::cachekey::find_repo_root_fast(&self.project)
            .unwrap_or_else(|| self.project.clone());
        root.canonicalize().unwrap_or(root)
    }

    fn daemon(&self, op: Op) -> Result<Value, String> {
        let mut conn = rma_hook::daemon::connect(&self.cfg)
            .ok_or("the rtk_mult_agent daemon is not reachable")?;
        let r = conn.request(op).map_err(|e| e.to_string())?;
        if r.ok {
            Ok(r.data)
        } else {
            Err(r.error.unwrap_or_else(|| "daemon error".into()))
        }
    }

    /// Handle one JSON-RPC message; `None` for notifications.
    pub fn handle(&self, msg: &Value) -> Option<Value> {
        let id = msg.get("id").cloned()?;
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(Value::as_str);
                let v = asked
                    .filter(|a| PROTOCOL_VERSIONS.contains(a))
                    .unwrap_or(PROTOCOL_VERSIONS[0]);
                Ok(json!({
                    "protocolVersion": v,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION") },
                    "instructions": INSTRUCTIONS,
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools() })),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                Ok(self.call(name, &args))
            }
            _ => Err((-32601, format!("method not found: {method}"))),
        };
        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err((code, m)) => {
                json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": m } })
            }
        })
    }

    pub fn call(&self, name: &str, a: &Value) -> Value {
        let r = match name {
            "rma_map" => self.map(a),
            "rma_deps_map" => self.deps_map(a),
            "rma_board_post" => self.board_post(a),
            "rma_board_query" => self.board_query(a),
            "rma_handoff" => Ok(self.handoff(a)),
            "rma_recall" => self.recall(a),
            "rma_budget" => self.budget(),
            "rma_bulk_read" => self.bulk_read(a),
            _ => Err(format!("unknown tool {name}")),
        };
        match r {
            Ok(t) => text_result(t, false),
            Err(e) => text_result(format!("rma: {e}"), true),
        }
    }

    fn map(&self, a: &Value) -> Result<String, String> {
        let max = a
            .get("max_chars")
            .and_then(Value::as_u64)
            .map(|m| m as usize)
            .unwrap_or(self.cfg.map.max_chars)
            .clamp(500, MAX_TEXT);
        let root = rma_core::cachekey::find_repo_root_fast(&self.project)
            .ok_or("not inside a git repository")?;
        rma_map::build_shared(&root, max, &rma_core::paths::maps_dir())
            .map(|(m, _)| m.text)
            .map_err(|e| e.to_string())
    }

    fn deps_map(&self, a: &Value) -> Result<String, String> {
        let max = a
            .get("max_chars")
            .and_then(Value::as_u64)
            .map(|m| m as usize)
            .unwrap_or(self.cfg.map.max_chars)
            .clamp(500, MAX_TEXT);
        let root = rma_core::cachekey::find_repo_root_fast(&self.project)
            .ok_or("not inside a git repository")?;
        rma_map::deps_map(
            &root,
            &self.cfg.map.related,
            arg_str(a, "name"),
            max,
            &rma_core::paths::maps_dir(),
        )
        .map_err(|e| e.to_string())
    }

    fn board_post(&self, a: &Value) -> Result<String, String> {
        let (Some(topic), Some(text)) = (arg_str(a, "topic"), arg_str(a, "text")) else {
            return Err("topic and text are required".into());
        };
        let r = self.daemon(Op::BoardPost(BoardPost {
            repo: self.repo().display().to_string(),
            session_id: None,
            author: MCP_AGENT.into(),
            topic: topic.into(),
            text: text.into(),
        }))?;
        let n = r["redacted"].as_u64().unwrap_or(0);
        Ok(format!(
            "posted #{}{}",
            r["id"],
            if n > 0 {
                format!(" ({n} secret-like value(s) redacted)")
            } else {
                String::new()
            }
        ))
    }

    fn board_query(&self, a: &Value) -> Result<String, String> {
        let r = self.daemon(Op::BoardQuery(BoardQuery {
            repo: self.repo().display().to_string(),
            topic: arg_str(a, "topic").map(String::from),
            contains: arg_str(a, "contains").map(String::from),
            limit: a.get("limit").and_then(Value::as_u64).unwrap_or(20) as u32,
        }))?;
        let entries: Vec<BoardEntry> = serde_json::from_value(r).map_err(|e| e.to_string())?;
        if entries.is_empty() {
            return Ok("no findings on the board for this repo".into());
        }
        let now = rma_core::protocol::now_ms();
        Ok(entries
            .iter()
            .map(|e| {
                format!(
                    "#{} [{}] {} ago: {}",
                    e.id,
                    e.topic,
                    rma_hook::exec::human_age(now - e.ts_ms),
                    e.text
                )
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    fn handoff(&self, a: &Value) -> String {
        let h = rma_handoff::Handoff {
            summary: arg_str(a, "summary").unwrap_or("").into(),
            files_touched: arg_list(a, "files_touched"),
            decisions: arg_list(a, "decisions"),
            open_issues: arg_list(a, "open_issues"),
            next_steps: arg_list(a, "next_steps"),
        };
        let text = rma_handoff::render(&h, self.cfg.handoff.max_tokens);
        // Best effort: also share it; the report itself is what matters.
        let _ = self.daemon(Op::BoardPost(BoardPost {
            repo: self.repo().display().to_string(),
            session_id: None,
            author: MCP_AGENT.into(),
            topic: "handoff".into(),
            text: text.clone(),
        }));
        format!("{text}\n(Return the report above as your final message.)")
    }

    fn recall(&self, a: &Value) -> Result<String, String> {
        let id = a
            .get("entry_id")
            .and_then(Value::as_i64)
            .ok_or("entry_id is required")?;
        let r = self.daemon(Op::Recall { entry_id: id })?;
        if r.is_null() {
            return Err(format!(
                "entry {id} is gone (expired, invalidated) or not shareable; run the command again"
            ));
        }
        let mut t = format!(
            "[rma recall: `{}`, {} ago, exit {}]\n{}",
            r["cmd"].as_str().unwrap_or(""),
            rma_hook::exec::human_age(r["age_ms"].as_i64().unwrap_or(0)),
            r["exit_code"],
            r["stdout"].as_str().unwrap_or("")
        );
        if let Some(e) = r["stderr"].as_str().filter(|e| !e.is_empty()) {
            t.push_str(&format!("\n[stderr]\n{e}"));
        }
        Ok(t)
    }

    fn budget(&self) -> Result<String, String> {
        let db = rma_core::paths::db_file();
        if !db.exists() {
            return Ok("no ledger data yet".into());
        }
        let store = rma_daemon::store::Store::open(&db).map_err(|e| e.to_string())?;
        let rows = store.gain(&Default::default()).map_err(|e| e.to_string())?;
        let Some(latest) = rows.iter().max_by_key(|r| r.last_ts_ms) else {
            return Ok("no ledger data yet".into());
        };
        let session = latest.session_id.clone();
        let rows: Vec<_> = rows.iter().filter(|r| r.session_id == session).collect();
        let total: u64 = rows
            .iter()
            .map(|r| rma_core::estimate_tokens(r.output_bytes))
            .sum();
        let b = &self.cfg.budgets;
        let now = rma_core::protocol::now_ms();
        let mut out = format!(
            "session {} (estimated tokens of tool output; limits: agent soft {} hard {}, session soft {} hard {}, all sessions/24h soft {} hard {}; 0 = none)\n",
            &session[..session.len().min(8)],
            b.per_agent_soft,
            b.per_agent_hard,
            b.per_session_soft,
            b.per_session_hard,
            b.global_daily_soft,
            b.global_daily_hard
        );
        let mut global = 0;
        for r in rows {
            let t = rma_core::estimate_tokens(r.output_bytes);
            let is_main = r.agent == rma_core::agent::MAIN_AGENT;
            let spent = store
                .spend(&r.session_id, &r.agent, now)
                .map_err(|e| e.to_string())?;
            global = spent.global_24h;
            let (level, _) = rma_core::budget::level(b, spent, is_main);
            out.push_str(&format!(
                "{} ({}): ~{t} tokens, {:?}\n",
                r.agent,
                r.agent_type.as_deref().unwrap_or("-"),
                level
            ));
        }
        out.push_str(&format!(
            "session total: ~{total} tokens; all sessions, last 24h: ~{global} tokens"
        ));
        Ok(out)
    }

    /// Cache key for a bulk-read: question, each file's canonical path and stat, the rtk
    /// binary's stat. `None` (no caching) if a path is missing or a directory.
    fn bulk_key(&self, question: &str, paths: &[String], rtk: &Path) -> Option<String> {
        let mut h = blake3::Hasher::new();
        h.update(b"rma-bulk-read-v1\0");
        h.update(question.as_bytes());
        h.update(b"\0");
        h.update(rma_core::cachekey::stat_sig(rtk).as_bytes());
        for p in paths {
            let path = self.project.join(p);
            let canon = path.canonicalize().ok()?;
            if !canon.is_file() {
                return None;
            }
            h.update(b"\0");
            h.update(canon.as_os_str().as_encoded_bytes());
            h.update(rma_core::cachekey::stat_sig(&canon).as_bytes());
        }
        Some(h.finalize().to_hex().to_string())
    }

    fn run_bulk(
        &self,
        rtk: &Path,
        question: &str,
        paths: &[String],
    ) -> Result<(Vec<u8>, Vec<u8>, i32, u64), String> {
        let start = Instant::now();
        let mut child = Command::new(rtk)
            .arg("bulk-read")
            .arg("--question")
            .arg(question)
            .args(paths)
            .current_dir(&self.project)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run {}: {e}", rtk.display()))?;
        let mut so = child.stdout.take().expect("piped");
        let mut se = child.stderr.take().expect("piped");
        let t = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = se.read_to_end(&mut b);
            b
        });
        let mut out = Vec::new();
        let _ = so.read_to_end(&mut out);
        let err = t.join().unwrap_or_default();
        let status = child.wait().map_err(|e| e.to_string())?;
        Ok((
            out,
            err,
            status.code().unwrap_or(1),
            start.elapsed().as_millis() as u64,
        ))
    }

    fn bulk_text(
        out: &[u8],
        err: &[u8],
        code: i32,
        header: Option<String>,
    ) -> Result<String, String> {
        let mut t = header.unwrap_or_default();
        t.push_str(&String::from_utf8_lossy(out));
        if !err.is_empty() {
            t.push_str(&format!("\n[stderr]\n{}", String::from_utf8_lossy(err)));
        }
        if code == 0 {
            Ok(t)
        } else {
            Err(format!("rtk bulk-read exited {code}\n{t}"))
        }
    }

    fn bulk_read(&self, a: &Value) -> Result<String, String> {
        let question = arg_str(a, "question").ok_or("question is required")?;
        let paths = arg_list(a, "paths");
        if paths.is_empty() {
            return Err("paths is required".into());
        }
        let rtk = which(&self.cfg.rtk.binary).ok_or("rtk not found on PATH")?;
        let Some(key) = self.bulk_key(question, &paths, &rtk) else {
            let (o, e, c, _) = self.run_bulk(&rtk, question, &paths)?;
            return Self::bulk_text(&o, &e, c, None);
        };
        let Some(mut conn) = rma_hook::daemon::connect(&self.cfg) else {
            let (o, e, c, _) = self.run_bulk(&rtk, question, &paths)?;
            return Self::bulk_text(&o, &e, c, None);
        };
        let begin = CacheBegin {
            scope_id: "r".into(),
            key: key.clone(),
            repo: self.repo().display().to_string(),
            session_id: MCP_AGENT.into(),
            agent: MCP_AGENT.into(),
            tool_use_id: String::new(),
            cmd: format!("rtk bulk-read --question {question:?} {}", paths.join(" ")),
            ttl_ms: self.cfg.cache.ttl_secs.max(3600) * 1000,
            repeat_pointer: false,
            ..Default::default()
        };
        let _ = conn.set_read_timeout(Some(std::time::Duration::from_secs(15 * 60)));
        let reply = conn
            .request(Op::CacheBegin(begin))
            .ok()
            .filter(|r| r.ok)
            .and_then(|r| serde_json::from_value::<CacheReply>(r.data).ok());
        match reply {
            Some(CacheReply::Hit { entry, waited, .. }) => {
                let header = format!(
                    "[rma cache hit: same bulk-read answer {} {} ago; files unchanged]\n",
                    if waited {
                        "as the identical call in progress,"
                    } else {
                        "as an identical call"
                    },
                    rma_hook::exec::human_age(entry.age_ms)
                );
                Self::bulk_text(
                    &unb64(&entry.stdout_b64),
                    &unb64(&entry.stderr_b64),
                    entry.exit_code,
                    Some(header),
                )
            }
            Some(CacheReply::Lead) => {
                let (o, e, c, ms) = self.run_bulk(&rtk, question, &paths)?;
                let key_after = self.bulk_key(question, &paths, &rtk);
                let _ = conn.request(Op::CacheEnd(CacheEnd {
                    key_after,
                    stdout_b64: b64(&o),
                    stderr_b64: b64(&e),
                    exit_code: c,
                    duration_ms: ms,
                    storable: c == 0,
                }));
                Self::bulk_text(&o, &e, c, None)
            }
            _ => {
                let (o, e, c, _) = self.run_bulk(&rtk, question, &paths)?;
                Self::bulk_text(&o, &e, c, None)
            }
        }
    }
}

/// Serve until stdin closes.
pub fn serve(cfg: Config, input: impl BufRead, mut output: impl Write) -> anyhow::Result<()> {
    let server = Server::new(cfg);
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => server.handle(&msg),
            Err(e) => Some(json!({ "jsonrpc": "2.0", "id": null,
                "error": { "code": -32700, "message": format!("parse error: {e}") } })),
        };
        if let Some(r) = resp {
            serde_json::to_writer(&mut output, &r)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(dir: &Path) -> Server {
        let mut cfg = Config::default();
        cfg.daemon.autostart = false;
        Server {
            cfg,
            project: dir.to_path_buf(),
        }
    }

    fn rpc(s: &Server, method: &str, params: Value) -> Value {
        s.handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
            .unwrap()
    }

    #[test]
    fn initialize_list_and_notifications() {
        let d = tempfile::tempdir().unwrap();
        let s = server(d.path());
        let r = rpc(&s, "initialize", json!({ "protocolVersion": "2025-03-26" }));
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(r["result"]["serverInfo"]["name"], SERVER_NAME);
        let r = rpc(&s, "initialize", json!({ "protocolVersion": "1999-01-01" }));
        assert_eq!(r["result"]["protocolVersion"], PROTOCOL_VERSIONS[0]);
        assert!(s
            .handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .is_none());
        let tools = rpc(&s, "tools/list", json!({}));
        let names: Vec<_> = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(names.len(), 8);
        assert!(names.iter().all(|n| n.starts_with("rma_")));
        assert_eq!(rpc(&s, "nope", json!({}))["error"]["code"], -32601);
    }

    #[test]
    fn map_tool_and_errors_are_tool_errors() {
        let d = tempfile::tempdir().unwrap();
        let s = server(d.path());
        let r = rpc(
            &s,
            "tools/call",
            json!({ "name": "rma_map", "arguments": {} }),
        );
        assert_eq!(r["result"]["isError"], true, "not a repo");
        assert!(Command::new("git")
            .args(["init", "-q"])
            .current_dir(d.path())
            .status()
            .unwrap()
            .success());
        std::fs::write(d.path().join("lib.rs"), "").unwrap();
        let r = rpc(
            &s,
            "tools/call",
            json!({ "name": "rma_map", "arguments": {} }),
        );
        assert_eq!(r["result"]["isError"], false);
        assert!(r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("lib.rs"));
        // A live rmad on a dev machine (global hook installed) would accept the post, and
        // writing to its board from a test is wrong: check the no-daemon path only.
        if rma_hook::daemon::connect(&s.cfg).is_none() {
            let r = rpc(
                &s,
                "tools/call",
                json!({ "name": "rma_board_post", "arguments": { "topic": "x", "text": "y" } }),
            );
            assert_eq!(
                r["result"]["isError"], true,
                "no daemon: tool error, not a crash"
            );
        }
        let r = rpc(
            &s,
            "tools/call",
            json!({ "name": "bogus", "arguments": {} }),
        );
        assert_eq!(r["result"]["isError"], true);
    }

    #[test]
    fn handoff_works_without_daemon() {
        let d = tempfile::tempdir().unwrap();
        let s = server(d.path());
        let r = rpc(
            &s,
            "tools/call",
            json!({ "name": "rma_handoff", "arguments": {
            "summary": "fixed it", "files_touched": ["src/a.rs"] } }),
        );
        let t = r["result"]["content"][0]["text"].as_str().unwrap();
        assert!(t.starts_with("## Summary\nfixed it\n## Files touched\n- src/a.rs"));
    }

    #[test]
    fn serve_loop_handles_garbage() {
        let input = b"not json\n{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\n";
        let mut out = Vec::new();
        serve(Config::default(), &input[..], &mut out).unwrap();
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[0]["error"]["code"], -32700);
        assert_eq!(lines[1]["id"], 7);
        assert_eq!(lines[1]["result"], json!({}));
    }
}
