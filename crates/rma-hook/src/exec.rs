//! `rma exec -- <command>`: runs inside the agent's Bash shell in place of a cacheable
//! read-only command (the hook substituted it). Serves a cached result, waits for an
//! identical run in flight, or runs the command and offers the result to the cache.
//!
//! Every failure path runs the real command: a stale cached result is worse than none.

use rma_core::cachekey::{self, KeyInput};
use rma_core::cmdline::{self, Segment};
use rma_core::config::{CacheScope, RepeatMode};
use rma_core::protocol::{b64, unb64, CacheBegin, CacheEnd, CacheReply, CachedOutput, Op};
use rma_core::Config;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default)]
pub struct ExecArgs {
    pub session: String,
    pub agent: String,
    pub agent_type: Option<String>,
    pub tool_use: String,
    /// stdout feeds a `|` (see `cmdline::WrapPoint`).
    pub piped: bool,
    pub argv: Vec<String>,
}

/// Longest we wait for an identical run in flight (the Bash tool's own timeout is the
/// real limit; this only bounds a stuck daemon).
const WAIT_LIMIT: Duration = Duration::from_secs(15 * 60);

pub fn human_age(ms: i64) -> String {
    let s = (ms.max(0) / 1000) as u64;
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        _ => format!("{}h{}m", s / 3600, (s % 3600) / 60),
    }
}

/// Who produced a cached output, as short as possible: the header is re-sent with the
/// agent's context on every later turn.
fn who(e: &CachedOutput, same_agent: bool, session: &str) -> String {
    if same_agent {
        return "your earlier run".into();
    }
    // Another session (another terminal, possibly another repo): its agent names mean
    // nothing here.
    if e.producer_session != session {
        return "another session".into();
    }
    if e.producer_agent == rma_core::agent::MAIN_AGENT {
        "main agent".into()
    } else {
        let short: String = e.producer_agent.chars().take(8).collect();
        format!("agent {short}")
    }
}

/// Text printed for a cache reply. Separate from I/O for testing.
pub fn render_hit(
    e: &CachedOutput,
    pointer: bool,
    waited: bool,
    same_agent: bool,
    session: &str,
) -> (Vec<u8>, Vec<u8>) {
    let age = human_age(e.age_ms);
    if pointer {
        let msg = format!(
            "[rma: output unchanged since your identical run {age} ago and still in your context, \
             so it is not repeated. Run the same command again to get the full output \
             (or MCP rma_recall entry_id={}).]\n",
            e.entry_id
        );
        return (msg.into_bytes(), vec![]);
    }
    let header = if waited {
        format!(
            "[rma cache hit: {}, run in progress]\n",
            who(e, same_agent, session)
        )
    } else {
        format!(
            "[rma cache hit: {}, {age} ago]\n",
            who(e, same_agent, session)
        )
    };
    let mut out = header.into_bytes();
    out.extend(unb64(&e.stdout_b64));
    (out, unb64(&e.stderr_b64))
}

/// Exit codes whose output may be stored. Test runners and linters: only passing runs,
/// so a flaky failure is always re-run.
fn storable_exit(argv: &[String], code: i32) -> bool {
    let seg = Segment {
        words: argv.to_vec(),
        ..Default::default()
    };
    let logical = cmdline::logical_argv(&seg);
    code == 0
        || (code == 1
            && logical
                .first()
                .is_some_and(|c| matches!(cmdline::basename(c), "grep" | "egrep" | "fgrep" | "rg")))
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(1))
    }
    #[cfg(windows)]
    {
        status.code().unwrap_or(1)
    }
}

fn spawn_error(cmd: &str, e: &std::io::Error) -> i32 {
    match e.kind() {
        std::io::ErrorKind::NotFound => {
            eprintln!("{cmd}: command not found");
            127
        }
        _ => {
            eprintln!("{cmd}: {e}");
            126
        }
    }
}

/// Run with inherited stdio, as the shell would have.
pub fn run_direct(argv: &[String]) -> i32 {
    match Command::new(&argv[0]).args(&argv[1..]).status() {
        Ok(s) => exit_code(s),
        Err(e) => spawn_error(&argv[0], &e),
    }
}

struct Captured {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    code: i32,
    duration_ms: u64,
    /// More output than `cap`: streamed in full, kept only in part, not storable.
    truncated: bool,
}

/// Copy `src` to `dst` as it arrives, keeping up to `cap` bytes. When `dst` is closed
/// (`… | head` exited), stop reading: dropping `src` gives the child SIGPIPE on its next
/// write, exactly as without rma, and the run is not storable (non-zero exit).
fn tee(mut src: impl Read, mut dst: impl Write, cap: usize) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = match src.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if dst.write_all(&buf[..n]).and_then(|_| dst.flush()).is_err() {
            truncated = true;
            break;
        }
        if kept.len() + n <= cap {
            kept.extend_from_slice(&buf[..n]);
        } else {
            truncated = true;
        }
    }
    (kept, truncated)
}

/// Run the command, streaming its output to ours while keeping a copy for the cache.
/// `echo`: stream the output to our stdout/stderr while capturing (the normal case).
/// Without it nothing is printed and everything is kept (`cap` should then be unbounded).
fn run_capture(argv: &[String], cap: usize, echo: bool) -> Result<Captured, i32> {
    let start = Instant::now();
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| spawn_error(&argv[0], &e))?;
    let so = child.stdout.take().expect("piped");
    let se = child.stderr.take().expect("piped");
    let (t_out, t_err) = if echo {
        (
            std::thread::spawn(move || tee(so, std::io::stdout(), cap)),
            std::thread::spawn(move || tee(se, std::io::stderr(), cap)),
        )
    } else {
        (
            std::thread::spawn(move || tee(so, std::io::sink(), cap)),
            std::thread::spawn(move || tee(se, std::io::sink(), cap)),
        )
    };
    let (stdout, t1) = t_out.join().unwrap_or_default();
    let (stderr, t2) = t_err.join().unwrap_or_default();
    let status = child.wait().map_err(|e| spawn_error(&argv[0], &e))?;
    Ok(Captured {
        stdout,
        stderr,
        code: exit_code(status),
        duration_ms: start.elapsed().as_millis() as u64,
        truncated: t1 || t2,
    })
}

/// `git ls-files [pathspec…]` whose output goes straight to the agent (not into a pipe):
/// the same paths grouped by directory, one line per directory. RTK leaves this command
/// alone, and agents often list a whole repo with it. Lossless: every path is still
/// there. `None` when it wouldn't help or can't be done unambiguously (few lines, paths
/// with whitespace or git's quoting).
pub fn compact_listing(argv: &[String], stdout: &[u8]) -> Option<Vec<u8>> {
    if !is_ls_files(argv) {
        return None;
    }
    let text = std::str::from_utf8(stdout).ok()?;
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() < 12
        || !text.ends_with('\n')
        || lines
            .iter()
            .any(|l| l.is_empty() || l.starts_with('"') || l.contains(char::is_whitespace))
    {
        return None;
    }
    let mut out = format!(
        "[rma: the {} paths of git ls-files, grouped by directory]\n",
        lines.len()
    );
    let mut current: Option<&str> = None;
    for path in &lines {
        let (dir, file) = match path.rsplit_once('/') {
            Some((d, f)) => (d, f),
            None => ("", *path),
        };
        if current != Some(dir) {
            if current.is_some() {
                out.push('\n');
            }
            out.push_str(if dir.is_empty() { "." } else { dir });
            out.push_str("/:");
            current = Some(dir);
        }
        out.push(' ');
        out.push_str(file);
    }
    out.push('\n');
    (out.len() < stdout.len()).then(|| out.into_bytes())
}

/// `git ls-files` with only pathspecs (no options: they change what is printed).
fn is_ls_files(argv: &[String]) -> bool {
    let seg = Segment {
        words: argv.to_vec(),
        ..Default::default()
    };
    let logical = cmdline::logical_argv(&seg);
    logical.len() >= 2
        && cmdline::basename(&logical[0]) == "git"
        && logical[1] == "ls-files"
        && logical[2..].iter().all(|a| !a.starts_with('-'))
}

fn emit(stdout: &[u8], stderr: &[u8]) {
    let _ = std::io::stdout().write_all(stdout);
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().write_all(stderr);
}

pub fn scope_id(cfg: &Config, a: &ExecArgs) -> String {
    match cfg.cache.scope {
        CacheScope::Agent => format!("a:{}:{}", a.session, a.agent),
        CacheScope::Session => format!("s:{}", a.session),
        CacheScope::Repo => "r".into(),
    }
}

pub fn run(a: &ExecArgs, cfg: &Config) -> i32 {
    if a.argv.is_empty() {
        eprintln!("rma exec: missing command");
        return 2;
    }
    if !cfg.cache.enabled {
        return run_direct(&a.argv);
    }
    let Ok(cwd) = std::env::current_dir() else {
        return run_direct(&a.argv);
    };
    let seg = Segment {
        words: a.argv.clone(),
        ..Default::default()
    };
    let logical = cmdline::logical_argv(&seg).to_vec();
    // Re-check after shell expansion: `$VAR` or a glob may have produced something else.
    let Some(class) = cmdline::classify(&logical, &cfg.cache) else {
        return run_direct(&a.argv);
    };
    let deps = cfg
        .deps
        .enabled
        .then(|| cachekey::DepStores::detect(&cfg.deps));
    let input = KeyInput {
        argv: &a.argv,
        cwd: &cwd,
        class,
        max_dirty_paths: cfg.cache.max_dirty_paths,
        mode: cfg.cache.key_mode,
        deps: deps.as_ref(),
    };
    let key = cachekey::compute(&input);
    let Some(mut conn) = crate::daemon::connect(cfg) else {
        return run_direct(&a.argv);
    };
    let mut begin = CacheBegin {
        scope_id: scope_id(cfg, a),
        key: String::new(),
        repo: String::new(),
        session_id: a.session.clone(),
        agent: a.agent.clone(),
        agent_type: a.agent_type.clone(),
        tool_use_id: a.tool_use.clone(),
        cmd: a.argv.join(" "),
        // External state changes on its own: a short TTL, stated by the hit's age.
        ttl_ms: if class == cmdline::InputClass::External {
            cfg.cache.external_ttl_secs.min(cfg.cache.ttl_secs) * 1000
        } else {
            cfg.cache.ttl_secs * 1000
        },
        // A pointer in place of output would feed the message into the pipe's consumer.
        repeat_pointer: cfg.cache.repeat == RepeatMode::Pointer && !a.piped,
        bypass_reason: None,
    };
    let key = match key {
        Ok(k) => k,
        Err(e) => {
            begin.bypass_reason = Some(e.to_string());
            let _ = conn.request(Op::CacheBegin(begin));
            return run_direct(&a.argv);
        }
    };
    begin.key = key.digest.clone();
    begin.repo = key.repo_root.display().to_string();

    // Adaptive intensity: past a soft budget, repeats become pointers even with repeat=full.
    if cfg.budgets.any() && !begin.repeat_pointer && !a.piped {
        let q = rma_core::protocol::BudgetQuery {
            session_id: a.session.clone(),
            agent: a.agent.clone(),
            is_main: a.agent == rma_core::agent::MAIN_AGENT,
            limits: cfg.budgets.clone(),
            notify: false,
        };
        let st: Option<rma_core::protocol::BudgetStatus> = conn
            .request(Op::BudgetCheck(q))
            .ok()
            .filter(|r| r.ok)
            .and_then(|r| serde_json::from_value(r.data).ok());
        if st.is_some_and(|s| s.level >= rma_core::budget::Level::Soft) {
            begin.repeat_pointer = true;
        }
    }
    let _ = conn.set_read_timeout(Some(WAIT_LIMIT));
    let reply = conn
        .request(Op::CacheBegin(begin))
        .ok()
        .filter(|r| r.ok)
        .and_then(|r| serde_json::from_value::<CacheReply>(r.data).ok());
    let _ = conn.set_read_timeout(Some(Duration::from_millis(
        cfg.daemon.request_timeout_ms.max(1000),
    )));

    match reply {
        Some(CacheReply::Hit {
            entry,
            pointer,
            waited,
            same_agent,
        }) => {
            let mut entry = entry;
            if !a.piped && !pointer {
                if let Some(c) = compact_listing(&a.argv, &unb64(&entry.stdout_b64)) {
                    entry.stdout_b64 = b64(&c);
                }
            }
            let (mut out, mut err) = render_hit(&entry, pointer, waited, same_agent, &a.session);
            if a.piped {
                // Keep the consumer's input identical to the real output; the header
                // (still never silent) goes to stderr.
                let header_len = out.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1);
                let header: Vec<u8> = out.drain(..header_len).collect();
                err.splice(0..0, header);
            }
            emit(&out, &err);
            entry.exit_code
        }
        Some(CacheReply::Lead) => {
            let cap = cfg.cache.max_output_bytes.min(usize::MAX as u64) as usize;
            // A listing we may compact is captured silently and printed afterwards.
            let compactable = !a.piped && is_ls_files(&a.argv);
            let limit = if compactable { usize::MAX } else { cap };
            let c = match run_capture(&a.argv, limit, !compactable) {
                Ok(c) => c,
                Err(code) => return code, // CacheEnd not sent: daemon releases waiters.
            };
            if compactable {
                let shown = compact_listing(&a.argv, &c.stdout);
                emit(shown.as_deref().unwrap_or(&c.stdout), &c.stderr);
            }
            let key_after = cachekey::compute(&input).ok().map(|k| k.digest);
            let storable = storable_exit(&a.argv, c.code)
                && !c.truncated
                && (c.stdout.len() + c.stderr.len()) as u64 <= cfg.cache.max_output_bytes;
            let _ = conn.request(Op::CacheEnd(CacheEnd {
                key_after,
                stdout_b64: b64(&c.stdout),
                stderr_b64: b64(&c.stderr),
                exit_code: c.code,
                duration_ms: c.duration_ms,
                storable,
            }));
            c.code
        }
        Some(CacheReply::Bypass { .. }) | None => run_direct(&a.argv),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(agent: &str, ty: Option<&str>, out: &str) -> CachedOutput {
        CachedOutput {
            entry_id: 1,
            stdout_b64: b64(out.as_bytes()),
            stderr_b64: b64(b"warn\n"),
            exit_code: 0,
            producer_session: "s".into(),
            producer_agent: agent.into(),
            producer_agent_type: ty.map(String::from),
            age_ms: 42_000,
            duration_ms: 10,
        }
    }

    #[test]
    fn hit_is_never_silent() {
        let (out, err) = render_hit(
            &entry("aed1bdbd8276", Some("Explore"), "clean\n"),
            false,
            false,
            false,
            "s",
        );
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with("[rma cache hit: agent aed1bdbd, 42s ago]\n"));
        assert!(out.ends_with("clean\n"));
        assert_eq!(err, b"warn\n");
        let (out, _) = render_hit(&entry("main", None, "x"), false, true, false, "s");
        assert!(String::from_utf8(out)
            .unwrap()
            .contains("[rma cache hit: main agent, run in progress]"));
        let (out, _) = render_hit(&entry("main", None, "x"), false, false, false, "other");
        assert!(String::from_utf8(out)
            .unwrap()
            .starts_with("[rma cache hit: another session, 42s ago]"));
    }

    #[test]
    fn pointer_replaces_output() {
        let (out, err) = render_hit(&entry("a", None, "big output"), true, false, true, "s");
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("unchanged since your identical run 42s ago"));
        assert!(!out.contains("big output"));
        assert!(err.is_empty());
    }

    #[test]
    fn storable_exit_codes() {
        let v = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert!(storable_exit(&v("rtk git status"), 0));
        assert!(!storable_exit(&v("rtk git status"), 1));
        assert!(storable_exit(&v("rtk grep foo a"), 1), "grep: no match");
        assert!(!storable_exit(&v("rtk grep foo a"), 2));
        assert!(storable_exit(&v("rtk cargo test"), 0));
        assert!(
            !storable_exit(&v("rtk cargo test"), 101),
            "failing tests re-run"
        );
    }

    #[test]
    fn tee_streams_keeps_up_to_cap_and_stops_on_a_closed_reader() {
        let (kept, trunc) = tee(&b"hello world"[..], Vec::new(), 100);
        assert_eq!((kept.as_slice(), trunc), (&b"hello world"[..], false));
        let mut sink = Vec::new();
        let (kept, trunc) = tee(&b"hello world"[..], &mut sink, 5);
        assert_eq!(sink, b"hello world", "streams everything");
        assert!(kept.is_empty() && trunc, "a chunk over the cap is not kept");

        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (_, trunc) = tee(&b"data"[..], Closed, 100);
        assert!(trunc);
    }

    #[test]
    fn ages() {
        assert_eq!(human_age(0), "0s");
        assert_eq!(human_age(61_000), "1m");
        assert_eq!(human_age(3_720_000), "1h2m");
    }

    #[test]
    fn ls_files_listing_is_grouped_losslessly() {
        let argv: Vec<String> = ["git", "ls-files"].map(String::from).to_vec();
        let mut paths: Vec<String> = vec!["Cargo.toml".into(), "README.md".into()];
        for i in 0..10 {
            paths.push(format!("crates/rma-core/src/module_{i}.rs"));
        }
        for i in 0..6 {
            paths.push(format!("crates/rma-daemon/src/part_{i}.rs"));
        }
        paths.push("docs/ARCHITECTURE.md".into());
        let raw = format!("{}\n", paths.join("\n"));
        let out = String::from_utf8(compact_listing(&argv, raw.as_bytes()).unwrap()).unwrap();
        assert!(out.len() < raw.len());
        assert!(out.starts_with("[rma: the 19 paths of git ls-files, grouped by directory]\n"));
        assert!(out.contains("\n./: Cargo.toml README.md\n"));
        assert!(out.contains("\ncrates/rma-daemon/src/: part_0.rs part_1.rs"));
        // Every path can be rebuilt.
        let mut rebuilt = Vec::new();
        for line in out.lines().skip(1) {
            let (dir, files) = line.split_once("/: ").unwrap();
            for f in files.split(' ') {
                rebuilt.push(if dir == "." {
                    f.to_string()
                } else {
                    format!("{dir}/{f}")
                });
            }
        }
        assert_eq!(rebuilt, paths);
        // Not compacted: options, few lines, ambiguous names, other commands.
        let opt: Vec<String> = ["git", "ls-files", "-s"].map(String::from).to_vec();
        assert!(compact_listing(&opt, raw.as_bytes()).is_none());
        assert!(compact_listing(&argv, b"a\nb\n").is_none());
        let spaced = raw.replace("docs/ARCHITECTURE.md", "docs/A file.md");
        assert!(compact_listing(&argv, spaced.as_bytes()).is_none());
        let ls: Vec<String> = ["ls", "-R"].map(String::from).to_vec();
        assert!(compact_listing(&ls, raw.as_bytes()).is_none());
    }
}
