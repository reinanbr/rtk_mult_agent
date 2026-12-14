//! Phase 2 API proxy (docs/PROXY_DESIGN.md): an Anthropic-compatible HTTP endpoint on
//! loopback that forwards every request to the upstream API and records the response's
//! real `usage` in the rma ledger, attributed to the session/agent whose tool results the
//! request carries.
//!
//! - P1 (always): observe only. Request and response bytes are forwarded unchanged
//!   (except hop-by-hop headers and `accept-encoding: identity` upstream, so `usage` can
//!   be read from the stream). Responses stream through chunk by chunk.
//! - P2 (`proxy.dedup_tool_results`, off): identical tool results replaced by a reference.
//! - P5 (`proxy.route`, empty): model per subagent type.
//!
//! Credentials are forwarded untouched and never logged or stored. If the daemon is
//! unreachable the request is still forwarded; only the record is lost.

pub mod transform;
pub mod usage;

use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::{Request, Response, StatusCode};
use rma_core::config::ProxyConfig;
use rma_core::protocol::{Attribution, Op, ProxyUsage};
use rma_core::Config;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Instant;
use tokio::net::TcpListener;

/// Answered by the proxy itself (never forwarded): `rma proxy status`.
pub const HEALTH_PATH: &str = "/__rma/health";

type Body = http_body_util::combinators::BoxBody<Bytes, std::io::Error>;

pub struct Proxy {
    cfg: Config,
    client: reqwest::Client,
    upstream: String,
}

/// Headers that describe one hop, not the message.
fn hop_by_hop(name: &str) -> bool {
    matches!(
        name,
        "host"
            | "connection"
            | "keep-alive"
            | "proxy-connection"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
            | "accept-encoding"
    )
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn text_response(status: StatusCode, msg: &str) -> Response<Body> {
    let body = serde_json::json!({
        "type": "error",
        "error": {"type": "rma_proxy_error", "message": msg}
    })
    .to_string();
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(
            Full::new(Bytes::from(body))
                .map_err(|e: Infallible| match e {})
                .boxed(),
        )
        .expect("valid response")
}

/// Ask the daemon (blocking client, off the async threads). `None` on any failure.
async fn daemon_call(cfg: Config, op: Op) -> Option<serde_json::Value> {
    tokio::task::spawn_blocking(move || {
        let mut conn = rma_hook::daemon::connect(&cfg)?;
        conn.request(op).ok().filter(|r| r.ok).map(|r| r.data)
    })
    .await
    .ok()
    .flatten()
}

/// What we learned about a request before forwarding it.
#[derive(Default)]
struct RequestInfo {
    attribution: Option<Attribution>,
    model: Option<String>,
    routed_from: Option<String>,
    /// P6: the effort level the client asked for, when it was lowered.
    effort_from: Option<String>,
    dedup: transform::DedupStats,
}

/// Identifies a running proxy: its full configuration and data directory. `rma proxy
/// start` reuses a proxy on the port only if this matches, so a proxy started from
/// another data dir or with another config is never mistaken for ours.
pub fn instance_id(cfg: &Config) -> String {
    let mut h = blake3::Hasher::new();
    h.update(&serde_json::to_vec(cfg).unwrap_or_default());
    h.update(rma_core::paths::data_dir().as_os_str().as_encoded_bytes());
    h.finalize().to_hex()[..16].to_string()
}

impl Proxy {
    pub fn new(cfg: Config) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(30))
            // No overall timeout: long generations stream for minutes.
            .build()?;
        let upstream = cfg.proxy.upstream.trim_end_matches('/').to_string();
        Ok(Self {
            cfg,
            client,
            upstream,
        })
    }

    fn pcfg(&self) -> &ProxyConfig {
        &self.cfg.proxy
    }

    /// Inspect (and, if enabled, transform) a Messages request body. `subagent`: the
    /// request carries Claude Code's `x-claude-code-agent-id` header.
    async fn prepare(&self, body: Bytes, subagent: bool) -> (Bytes, RequestInfo) {
        let mut info = RequestInfo::default();
        let Ok(mut v) = serde_json::from_slice::<serde_json::Value>(&body) else {
            return (body, info);
        };
        info.model = v.get("model").and_then(|m| m.as_str()).map(String::from);
        let ids = transform::tool_use_ids(&v);
        if !ids.is_empty() {
            info.attribution =
                daemon_call(self.cfg.clone(), Op::ProxyAttribute { tool_use_ids: ids })
                    .await
                    .and_then(|d| serde_json::from_value(d).ok())
                    .flatten();
        }
        let mut changed = false;
        if self.pcfg().dedup_tool_results {
            info.dedup = transform::dedup_tool_results(&mut v, self.pcfg().dedup_min_bytes);
            changed |= info.dedup.blocks > 0;
        }
        if !self.pcfg().route.is_empty() {
            let ty = info.attribution.as_ref().and_then(|a| a.agent_type.clone());
            if let Some(from) = transform::route(&mut v, ty.as_deref(), &self.pcfg().route) {
                info.model = v.get("model").and_then(|m| m.as_str()).map(String::from);
                info.routed_from = Some(from);
                changed = true;
            }
        }
        let sub_model = &self.pcfg().subagent_model;
        if subagent && info.routed_from.is_none() && !sub_model.is_empty() {
            let current = v.get("model").and_then(|m| m.as_str()).map(String::from);
            if let Some(cur) = current.filter(|c| c != sub_model) {
                v["model"] = serde_json::Value::String(sub_model.clone());
                info.model = Some(sub_model.clone());
                info.routed_from = Some(cur);
                changed = true;
            }
        }
        let effort = &self.pcfg().subagent_effort;
        if subagent && !effort.is_empty() {
            if let Some(from) = transform::lower_effort(&mut v, effort) {
                tracing::debug!("subagent effort {from} -> {effort}");
                info.effort_from = Some(from);
                changed = true;
            }
        }
        if !changed {
            // Byte-identical forwarding unless a transform applied.
            return (body, info);
        }
        match serde_json::to_vec(&v) {
            Ok(b) => (Bytes::from(b), info),
            // A transform that fails forwards the original.
            Err(_) => (body, RequestInfo::default()),
        }
    }

    pub async fn handle(self: Arc<Self>, req: Request<Incoming>) -> Response<Body> {
        let start = Instant::now();
        if req.uri().path() == HEALTH_PATH {
            let body = serde_json::json!({
                "rma_proxy": env!("CARGO_PKG_VERSION"),
                "upstream": self.upstream,
                "id": instance_id(&self.cfg),
            })
            .to_string();
            return Response::builder()
                .header("content-type", "application/json")
                .body(
                    Full::new(Bytes::from(body))
                        .map_err(|e: Infallible| match e {})
                        .boxed(),
                )
                .expect("valid response");
        }
        let (parts, body) = req.into_parts();
        if tracing::enabled!(tracing::Level::DEBUG) {
            // Names only: values carry credentials.
            let names: Vec<&str> = parts.headers.keys().map(|k| k.as_str()).collect();
            tracing::debug!(
                "{} {} headers: {}",
                parts.method,
                parts.uri.path(),
                names.join(",")
            );
        }
        let body = match http_body_util::Limited::new(body, self.pcfg().max_body_bytes)
            .collect()
            .await
        {
            Ok(b) => b.to_bytes(),
            Err(_) => {
                return text_response(StatusCode::PAYLOAD_TOO_LARGE, "request body too large")
            }
        };
        let path = parts
            .uri
            .path_and_query()
            .map(|p| p.as_str().to_string())
            .unwrap_or_else(|| "/".into());
        let is_messages =
            parts.method == hyper::Method::POST && parts.uri.path().ends_with("/v1/messages");
        // Claude Code sends its session id on every request (verified with 2.1.x).
        let header_session = parts
            .headers
            .get("x-claude-code-session-id")
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        let original_len = body.len();
        // Subagent requests also carry the agent id (verified with Claude Code 2.1.346);
        // the main agent's don't.
        let header_agent = parts
            .headers
            .get("x-claude-code-agent-id")
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        let subagent = header_agent.is_some();
        let (body, info) = if is_messages {
            self.prepare(body, subagent).await
        } else {
            (body, RequestInfo::default())
        };

        let url = format!("{}{}", self.upstream, path);
        let mut up = self.client.request(parts.method.clone(), &url);
        for (k, v) in &parts.headers {
            if !hop_by_hop(k.as_str()) {
                up = up.header(k, v);
            }
        }
        up = up.header("accept-encoding", "identity").body(body);
        let resp = match up.send().await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("upstream: {e}");
                return text_response(
                    StatusCode::BAD_GATEWAY,
                    &format!("rma-proxy: upstream: {e}"),
                );
            }
        };

        let status = resp.status();
        let mut builder = Response::builder().status(status.as_u16());
        for (k, v) in resp.headers() {
            if !hop_by_hop(k.as_str()) || k == "content-length" {
                builder = builder.header(k, v);
            }
        }
        let ctype = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(String::from);

        // Record once the stream ends (or the client goes away), from a guard.
        let record = is_messages.then(|| UsageRecord {
            tap: usage::UsageTap::new(ctype.as_deref()),
            cfg: self.cfg.clone(),
            row: ProxyUsage {
                ts_ms: now_ms(),
                attribution: match (&info.attribution, &header_session) {
                    (Some(_), _) => "tool_use".into(),
                    (None, Some(_)) => "header".into(),
                    (None, None) => "none".into(),
                },
                session_id: info
                    .attribution
                    .as_ref()
                    .map(|a| a.session_id.clone())
                    .or(header_session),
                agent: info
                    .attribution
                    .as_ref()
                    .map(|a| a.agent.clone())
                    .or(header_agent),
                agent_type: info.attribution.as_ref().and_then(|a| a.agent_type.clone()),
                repo: info.attribution.as_ref().and_then(|a| a.repo.clone()),
                path: parts.uri.path().to_string(),
                model: info.model.clone(),
                routed_from: info.routed_from.clone(),
                status: status.as_u16(),
                dedup_saved_bytes: info.dedup.saved_bytes,
                dedup_blocks: info.dedup.blocks,
                request_bytes: original_len as u64,
                ..Default::default()
            },
            start,
        });
        let mut record = record;
        let stream = resp.bytes_stream().map(move |chunk| {
            let chunk = chunk.map_err(std::io::Error::other)?;
            if let Some(r) = record.as_mut() {
                r.tap.feed(&chunk);
            }
            Ok::<_, std::io::Error>(Frame::data(chunk))
        });
        builder
            .body(BodyExt::boxed(StreamBody::new(stream)))
            .unwrap_or_else(|_| text_response(StatusCode::BAD_GATEWAY, "bad upstream response"))
    }
}

/// Sends the usage row when dropped (end of stream, error or client disconnect).
struct UsageRecord {
    tap: usage::UsageTap,
    cfg: Config,
    row: ProxyUsage,
    start: Instant,
}

impl Drop for UsageRecord {
    fn drop(&mut self) {
        let tap = std::mem::take(&mut self.tap);
        let u = tap.finish();
        let mut row = std::mem::take(&mut self.row);
        row.input_tokens = u.input;
        row.cache_creation_tokens = u.cache_creation;
        row.cache_read_tokens = u.cache_read;
        row.output_tokens = u.output;
        row.duration_ms = self.start.elapsed().as_millis() as u64;
        let cfg = self.cfg.clone();
        // Off the async threads; a lost record never affects the response.
        std::thread::spawn(move || {
            if let Some(mut c) = rma_hook::daemon::connect(&cfg) {
                let _ = c.request(Op::ProxyUsage(row));
            }
        });
    }
}

/// Serve until the listener fails. One task per connection (HTTP/1.1, keep-alive).
pub async fn serve(listener: TcpListener, cfg: Config) -> anyhow::Result<()> {
    let proxy = Arc::new(Proxy::new(cfg)?);
    loop {
        let (stream, _) = listener.accept().await?;
        let proxy = proxy.clone();
        tokio::spawn(async move {
            let io = hyper_util::rt::TokioIo::new(stream);
            let svc = hyper::service::service_fn(move |req| {
                let p = proxy.clone();
                async move { Ok::<_, Infallible>(p.handle(req).await) }
            });
            if let Err(e) = hyper::server::conn::http1::Builder::new()
                .serve_connection(io, svc)
                .await
            {
                tracing::debug!("connection: {e}");
            }
        });
    }
}

/// Refuse anything but a loopback address: the proxy forwards credentials.
pub fn check_listen(addr: &str) -> anyhow::Result<std::net::SocketAddr> {
    let a: std::net::SocketAddr = addr
        .parse()
        .map_err(|e| anyhow::anyhow!("proxy.listen {addr:?}: {e}"))?;
    if !a.ip().is_loopback() {
        anyhow::bail!("proxy.listen must be a loopback address (got {a})");
    }
    Ok(a)
}

/// The `rma-proxy` program: `rma-proxy [--listen ADDR] [--upstream URL]` runs the proxy in
/// the foreground (`rma proxy start|stop|status|env` manages it).
pub fn main_entry() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("RMA_LOG")
                .unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let mut cfg = rma_core::Config::load()?;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--listen" => cfg.proxy.listen = args.next().unwrap_or_default(),
            "--upstream" => cfg.proxy.upstream = args.next().unwrap_or_default(),
            "-h" | "--help" => {
                println!("usage: rma-proxy [--listen 127.0.0.1:8788] [--upstream URL]");
                return Ok(());
            }
            "-V" | "--version" => {
                println!("rma-proxy {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            other => anyhow::bail!("unknown argument {other:?}"),
        }
    }
    let addr = check_listen(&cfg.proxy.listen)?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let listener = tokio::net::TcpListener::bind(addr).await?;
        eprintln!(
            "rma-proxy listening on http://{} → {}",
            listener.local_addr()?,
            cfg.proxy.upstream
        );
        serve(listener, cfg).await
    })
}
