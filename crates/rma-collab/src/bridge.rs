//! Optional HTTP endpoint on 127.0.0.1 for programs that carry messages to and from agents
//! rma can't run. Off unless started (`rma chat serve`); every request needs the token
//! stored in a private file at start. It can read the conversation and add answers under the names of
//! outside agents, nothing else: it can't speak as the user or start an agent.
//!
//! ```text
//! GET  /v1/messages?after=m0003     → [message, …]
//! GET  /v1/prompt?agent=NAME        → text/markdown
//! POST /v1/messages  {"sender","content","type"?,"reply_to"?,"origin"?}  → message
//! ```

use crate::engine::{export_prompt, import};
use crate::message::{parse_id, Kind};
use crate::prompt::Task;
use crate::store::Store;
use anyhow::Result;
use rma_core::config::CollaborationConfig;
use serde::Deserialize;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

const MAX_BODY: usize = 1024 * 1024;
const MAX_HEAD: u64 = 16 * 1024;

pub struct Bridge {
    pub store: Store,
    pub cfg: CollaborationConfig,
    /// Names nobody may sign as over HTTP.
    pub run_here: Vec<String>,
    pub token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Incoming {
    sender: String,
    content: String,
    #[serde(rename = "type")]
    kind: Option<Kind>,
    reply_to: Option<String>,
    origin: Option<String>,
}

struct Answer(u16, &'static str, String);

fn error(code: u16, text: impl std::fmt::Display) -> Answer {
    Answer(
        code,
        "application/json",
        serde_json::json!({ "error": text.to_string() }).to_string(),
    )
}

impl Bridge {
    /// Serve until the process ends. One request per connection, one at a time.
    pub fn serve(&self, l: TcpListener) -> Result<()> {
        for s in l.incoming().flatten() {
            let _ = self.connection(s);
        }
        Ok(())
    }

    fn connection(&self, s: TcpStream) -> Result<()> {
        s.set_read_timeout(Some(Duration::from_secs(5)))?;
        s.set_write_timeout(Some(Duration::from_secs(5)))?;
        let mut r = BufReader::new(s.try_clone()?);
        let Answer(code, kind, body) = match self.request(&mut r) {
            Ok(a) => a,
            Err(e) => error(400, format!("{e:#}")),
        };
        let reason = match code {
            200 => "OK",
            201 => "Created",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            409 => "Conflict",
            413 => "Content Too Large",
            _ => "Bad Request",
        };
        let mut s = s;
        write!(
            s,
            "HTTP/1.1 {code} {reason}\r\nContent-Type: {kind}; charset=utf-8\r\nContent-Length: {}\r\n\
             Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )?;
        Ok(())
    }

    fn request(&self, r: &mut impl BufRead) -> Result<Answer> {
        let mut head = r.by_ref().take(MAX_HEAD);
        let mut first = String::new();
        head.read_line(&mut first)?;
        let mut parts = first.split_whitespace();
        let (method, target) = (
            parts.next().unwrap_or_default().to_string(),
            parts.next().unwrap_or_default().to_string(),
        );
        let (mut token, mut length, mut local) = (None, 0usize, false);
        loop {
            let mut line = String::new();
            if head.read_line(&mut line)? == 0 {
                anyhow::bail!("incomplete request");
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            let Some((k, v)) = line.split_once(':') else {
                continue;
            };
            let v = v.trim();
            match k.to_ascii_lowercase().as_str() {
                "authorization" => token = v.strip_prefix("Bearer ").map(String::from),
                "content-length" => length = v.parse()?,
                // A web page that rebinds its own name to 127.0.0.1 sends that name.
                "host" => {
                    let h = v.rsplit_once(':').map_or(v, |(h, _)| h);
                    local = matches!(h, "127.0.0.1" | "localhost");
                }
                _ => {}
            }
        }
        if !local {
            return Ok(error(403, "only local requests"));
        }
        // Hashes: comparing them says nothing about how much of the token was right.
        if token.map(|t| blake3::hash(t.as_bytes())) != Some(blake3::hash(self.token.as_bytes())) {
            return Ok(error(401, "missing or wrong token"));
        }
        if length > MAX_BODY {
            return Ok(error(413, "body over 1 MiB"));
        }
        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
        let param = |k: &str| {
            query
                .split('&')
                .filter_map(|p| p.split_once('='))
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        };
        match (method.as_str(), path) {
            ("GET", "/v1/messages") => {
                let after = match param("after") {
                    Some(a) => match parse_id(&a) {
                        Some(n) => n,
                        None => return Ok(error(400, "after: not a message id")),
                    },
                    None => 0,
                };
                let ms: Vec<_> = self
                    .store
                    .messages()?
                    .into_iter()
                    .filter(|m| m.seq() > after)
                    .collect();
                Ok(Answer(200, "application/json", serde_json::to_string(&ms)?))
            }
            ("GET", "/v1/prompt") => {
                let agent = param("agent").unwrap_or_default();
                if !rma_core::peers::valid_name(&agent) {
                    return Ok(error(400, "agent: missing or not a name"));
                }
                Ok(Answer(
                    200,
                    "text/markdown",
                    export_prompt(&self.store, &self.cfg, &agent, Task::Build)?,
                ))
            }
            ("POST", "/v1/messages") => {
                let mut body = vec![0; length];
                r.read_exact(&mut body)?;
                let i: Incoming = serde_json::from_slice(&body)?;
                let origin = i.origin.or(Some("http bridge".into()));
                Ok(
                    match import(
                        &self.store,
                        &self.run_here,
                        &i.sender,
                        &i.content,
                        i.kind,
                        i.reply_to,
                        origin,
                    )? {
                        Some(m) => Answer(201, "application/json", serde_json::to_string(&m)?),
                        None => error(409, "already imported"),
                    },
                )
            }
            _ => Ok(error(404, "no such endpoint")),
        }
    }
}
