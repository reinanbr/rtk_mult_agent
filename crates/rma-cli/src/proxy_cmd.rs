//! `rma proxy start|stop|status|env` and `rma gain --usage` (phase-2 proxy).

use crate::ui;
use anyhow::{Context, Result};
use rma_core::protocol::{GainQuery, Op, UsageGain};
use rma_core::Config;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum ProxyAction {
    /// Start rma-proxy in the background.
    Start,
    /// Stop the rma-proxy started by `start`.
    Stop,
    /// Is it answering, and what has it recorded?
    Status,
    /// Print the environment line that sends Claude Code through it.
    Env,
}

/// `rma-proxy`: `$RMA_PROXY`, then next to the running binary, then `PATH`.
fn proxy_path() -> PathBuf {
    if let Some(p) = std::env::var_os("RMA_PROXY").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    let name = format!("rma-proxy{}", std::env::consts::EXE_SUFFIX);
    if let Ok(exe) = std::env::current_exe() {
        if let Some(s) = exe.parent().map(|d| d.join(&name)) {
            if s.is_file() {
                return s;
            }
        }
    }
    PathBuf::from(name)
}

fn pid_file() -> PathBuf {
    rma_core::paths::runtime_dir().join("rma-proxy.pid")
}

/// GET the health endpoint over plain HTTP/1.1; the body on success.
pub fn health(listen: &str) -> Option<String> {
    let addr: std::net::SocketAddr = listen.parse().ok()?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    write!(
        s,
        "GET {} HTTP/1.1\r\nHost: {listen}\r\nConnection: close\r\n\r\n",
        rma_core_health_path()
    )
    .ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    let (head, body) = out.split_once("\r\n\r\n")?;
    head.starts_with("HTTP/1.1 200")
        .then(|| body.trim().to_string())
}

fn rma_core_health_path() -> &'static str {
    // Kept in step with rma_proxy::HEALTH_PATH (the CLI doesn't link the proxy).
    "/__rma/health"
}

pub fn base_url(cfg: &Config) -> String {
    format!("http://{}", cfg.proxy.listen)
}

pub fn run(action: ProxyAction) -> Result<i32> {
    let cfg = Config::load_or_default();
    let listen = cfg.proxy.listen.clone();
    match action {
        ProxyAction::Env => {
            println!("export ANTHROPIC_BASE_URL={}", base_url(&cfg));
            Ok(0)
        }
        ProxyAction::Status => {
            match health(&listen) {
                Some(b) => println!(
                    "{} {} {}",
                    ui::bold_green("● rma-proxy running at"),
                    ui::bold(&base_url(&cfg)),
                    ui::dim(&b)
                ),
                None => {
                    println!(
                        "{} rma-proxy not answering at {}",
                        ui::dim("○"),
                        base_url(&cfg)
                    );
                    return Ok(1);
                }
            }
            Ok(0)
        }
        ProxyAction::Start => {
            if let Some(b) = health(&listen) {
                let id = rma_proxy::instance_id(&cfg);
                if b.contains(&format!("\"id\":\"{id}\"")) {
                    println!(
                        "{} rma-proxy already running at {}",
                        ui::ok_mark(),
                        ui::bold(&base_url(&cfg))
                    );
                    return Ok(0);
                }
                // Ours but out of date (an older rma, or the config changed since it
                // started): the pid we recorded is still an rma-proxy. Restart it.
                let restarted = recorded_proxy_pid().is_some_and(|pid| {
                    kill(&pid)
                        && (0..100).any(|_| {
                            std::thread::sleep(Duration::from_millis(30));
                            health(&listen).is_none()
                        })
                });
                if !restarted {
                    eprintln!(
                        "another rma-proxy (other data dir or config) is listening at {}: {b}\n\
                         stop it (`rma proxy stop` with its RMA_HOME) or change [proxy] listen",
                        base_url(&cfg)
                    );
                    return Ok(1);
                }
                let _ = std::fs::remove_file(pid_file());
                eprintln!(
                    "{} restarting rma-proxy: the running one is from an older rma or config",
                    ui::ok_mark()
                );
            }
            let log = rma_core::paths::data_dir().join("rma-proxy.log");
            if let Some(d) = log.parent() {
                std::fs::create_dir_all(d)?;
            }
            let logf = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log)?;
            let mut cmd = Command::new(proxy_path());
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::from(logf));
            rma_hook::daemon::detach(&mut cmd);
            let child = cmd
                .spawn()
                .with_context(|| format!("start {}", proxy_path().display()))?;
            if let Some(d) = pid_file().parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(pid_file(), child.id().to_string())?;
            for _ in 0..50 {
                if health(&listen).is_some() {
                    println!(
                        "{} rma-proxy started at {}",
                        ui::ok_mark(),
                        ui::bold(&base_url(&cfg))
                    );
                    println!(
                        "  {} {}",
                        ui::dim("send Claude Code through it:"),
                        ui::cyan(&format!("export ANTHROPIC_BASE_URL={}", base_url(&cfg)))
                    );
                    return Ok(0);
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            eprintln!("rma-proxy did not come up; see {}", log.display());
            Ok(1)
        }
        ProxyAction::Stop => {
            let Ok(pid) = std::fs::read_to_string(pid_file()) else {
                println!("no rma-proxy started by `rma proxy start`");
                return Ok(0);
            };
            let pid = pid.trim().to_string();
            let ok = kill(&pid);
            let _ = std::fs::remove_file(pid_file());
            println!(
                "{}",
                if ok {
                    format!("{} rma-proxy stopped", ui::ok_mark())
                } else {
                    ui::dim("rma-proxy was not running")
                }
            );
            Ok(0)
        }
    }
}

fn kill(pid: &str) -> bool {
    if cfg!(windows) {
        Command::new("taskkill")
            .args(["/PID", pid, "/F"])
            .stdout(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    } else {
        Command::new("kill")
            .arg(pid)
            .status()
            .is_ok_and(|s| s.success())
    }
}

/// The pid `rma proxy start` recorded in this data dir, if it still names an `rma-proxy`
/// process (a stale pid file may name an unrelated process by now). Unix only: elsewhere
/// we can't check the name cheaply, and don't guess.
fn recorded_proxy_pid() -> Option<String> {
    let pid = std::fs::read_to_string(pid_file()).ok()?.trim().to_string();
    if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) || cfg!(windows) {
        return None;
    }
    let out = Command::new("ps")
        .args(["-p", &pid, "-o", "comm="])
        .output()
        .ok()?;
    let comm = String::from_utf8_lossy(&out.stdout);
    is_proxy_name(comm.trim()).then_some(pid)
}

/// `ps -o comm=`: a bare name on Linux (cut to 15 chars), a full path on macOS.
fn is_proxy_name(comm: &str) -> bool {
    let base = comm.rsplit('/').next().unwrap_or(comm);
    base == "rma-proxy" || base.starts_with("rma-proxy ")
}

/// `rma gain --usage`: real token usage per agent, from responses that went through the
/// proxy.
pub fn usage(cfg: &Config, session: Option<String>, by_repo: bool, json: bool) -> Result<i32> {
    let c = crate::client(cfg);
    let r = c
        .call(Op::ProxyGain(GainQuery {
            session_id: session,
            by_repo,
            ..Default::default()
        }))
        .context("daemon not reachable")?;
    let rows: Vec<UsageGain> = serde_json::from_value(r.data)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(0);
    }
    if rows.is_empty() {
        println!(
            "{} no proxy usage recorded {}",
            ui::warn_mark(),
            ui::dim("(start it with `rma proxy start` and set ANTHROPIC_BASE_URL)")
        );
        return Ok(0);
    }
    println!(
        "{}",
        ui::bold(&format!(
            "{:<9} {:<18} {:<14} {:>5} {:>10} {:>10} {:>11} {:>8} {:>7} {:>6}",
            "SESSION",
            "AGENT",
            "TYPE",
            "REQS",
            "INPUT",
            "CACHE WR",
            "CACHE RD",
            "OUTPUT",
            "DEDUP",
            "ROUTED"
        ))
    );
    let mut t = UsageGain::default();
    for r in &rows {
        println!(
            "{:<9} {:<18} {:<14} {:>5} {:>10} {:>10} {:>11} {:>8} {:>7} {:>6}",
            crate::short(r.session_id.as_deref().unwrap_or("-"), 8),
            crate::short(r.agent.as_deref().unwrap_or("(session only)"), 18),
            crate::short(r.agent_type.as_deref().unwrap_or("-"), 14),
            r.requests,
            ui::human(r.input_tokens),
            ui::human(r.cache_creation_tokens),
            ui::human(r.cache_read_tokens),
            ui::human(r.output_tokens),
            r.dedup_blocks,
            r.routed
        );
        t.requests += r.requests;
        t.input_tokens += r.input_tokens;
        t.cache_creation_tokens += r.cache_creation_tokens;
        t.cache_read_tokens += r.cache_read_tokens;
        t.output_tokens += r.output_tokens;
        t.dedup_blocks += r.dedup_blocks;
        t.dedup_saved_bytes += r.dedup_saved_bytes;
        t.routed += r.routed;
    }
    println!(
        "{}",
        ui::bold_green(&format!(
            "{:<9} {:<18} {:<14} {:>5} {:>10} {:>10} {:>11} {:>8} {:>7} {:>6}",
            "TOTAL",
            "",
            "",
            t.requests,
            ui::human(t.input_tokens),
            ui::human(t.cache_creation_tokens),
            ui::human(t.cache_read_tokens),
            ui::human(t.output_tokens),
            t.dedup_blocks,
            t.routed
        ))
    );
    println!(
        "{}",
        ui::dim(&format!(
        "Exact token counts from the API's `usage`. A request is attributed to an agent through \
         the tool results it carries; the first request of each agent has none \
         (session only). DEDUP: tool results replaced by a reference ({} bytes).",
        t.dedup_saved_bytes
    ))
    );
    Ok(0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn proxy_process_names() {
        use super::is_proxy_name;
        assert!(is_proxy_name("rma-proxy"));
        assert!(is_proxy_name("/Users/u/.cargo/bin/rma-proxy"));
        assert!(!is_proxy_name("rma"));
        assert!(!is_proxy_name("bash"));
        assert!(!is_proxy_name(""));
    }
}
