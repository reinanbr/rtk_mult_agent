//! `rma account`: several Claude accounts on one machine, one per terminal, all talking to
//! each other through the daemon (docs/ACCOUNTS.md).
//!
//! An account is a Claude Code config directory (`CLAUDE_CONFIG_DIR`) under
//! `<data dir>/accounts/<name>`. Its credentials and `.claude.json` are its own; settings,
//! instructions, agents, skills, plugins and project memory are symlinks to `~/.claude`, so
//! every account runs the same hooks and sees the same notes. `default` is `~/.claude`.

use crate::ui;
use anyhow::{bail, Context, Result};
use clap::Subcommand;
use rma_core::peers::{valid_name, DEFAULT_ACCOUNT};
use rma_core::Config;
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Subcommand)]
pub enum AccountAction {
    /// Create an account (or repair its links to ~/.claude), then sign in with
    /// `rma account run NAME` and `/login`.
    Add { name: String },
    /// Accounts, who is signed in to each, and the one this terminal uses.
    List,
    /// Start Claude Code as this account, with the peers MCP server so it can message the
    /// sessions of other accounts. Arguments after `--` go to `claude`.
    Run {
        name: String,
        /// Messages arrive at once, even in an idle session (development channel; Claude
        /// Code asks to confirm it). Default: `[peers] channel`.
        #[arg(long, overrides_with = "no_channel")]
        channel: bool,
        #[arg(long)]
        no_channel: bool,
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Shell code that switches this terminal to the account: `eval "$(rma account env NAME)"`.
    Env {
        name: String,
        /// Print fish syntax.
        #[arg(long)]
        fish: bool,
    },
    /// The account's config directory.
    Path { name: String },
    /// Delete an account's directory: its sign-in and its own state (the shared files stay).
    Remove {
        name: String,
        #[arg(long)]
        yes: bool,
    },
}

/// Entries of `~/.claude` every account shares (top-level `*.md` files too).
const SHARED: &[&str] = &[
    "settings.json",
    "agents",
    "commands",
    "skills",
    "output-styles",
    "plugins",
    "hooks",
    "projects",
    "plans",
];

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// Claude Code's own config dir, whatever `CLAUDE_CONFIG_DIR` this terminal has.
pub fn default_dir() -> PathBuf {
    home().join(".claude")
}

pub fn dir_of(name: &str) -> PathBuf {
    if name == DEFAULT_ACCOUNT {
        default_dir()
    } else {
        rma_core::paths::accounts_dir().join(name)
    }
}

/// `.claude.json` of a config dir (Claude Code keeps the default one in `$HOME`).
fn global_json(dir: &Path) -> PathBuf {
    if dir == default_dir() {
        home().join(".claude.json")
    } else {
        dir.join(".claude.json")
    }
}

fn check_name(name: &str) -> Result<()> {
    if !valid_name(name) {
        bail!("account names are 1–32 of a-z 0-9 - _ (got {name:?})");
    }
    Ok(())
}

fn existing(name: &str) -> Result<PathBuf> {
    check_name(name)?;
    let dir = dir_of(name);
    if name != DEFAULT_ACCOUNT && !dir.is_dir() {
        bail!("no account {name:?}: create it with `rma account add {name}`");
    }
    Ok(dir)
}

pub fn run(action: AccountAction) -> Result<i32> {
    match action {
        AccountAction::Add { name } => add(&name),
        AccountAction::List => list(),
        AccountAction::Run {
            name,
            channel,
            no_channel,
            args,
        } => {
            let cfg = Config::load_or_default();
            let channel = (cfg.peers.channel || channel) && !no_channel;
            launch(&name, channel, &args, &cfg)
        }
        AccountAction::Env { name, fish } => {
            let dir = existing(&name)?;
            print!("{}", env_script(&name, &dir, fish));
            Ok(0)
        }
        AccountAction::Path { name } => {
            println!("{}", existing(&name)?.display());
            Ok(0)
        }
        AccountAction::Remove { name, yes } => remove(&name, yes),
    }
}

// ---------------------------------------------------------------- add

/// What `link_shared` did to one entry.
#[derive(Debug, PartialEq, Eq)]
pub enum Link {
    Created,
    Kept,
    /// The account had its own copy (Claude Code replaced a link with a file): it was moved
    /// aside to this path and the link restored.
    Replaced(PathBuf),
}

/// Links every shared entry of `src` into `dst`. Entries missing from `src` are skipped.
pub fn link_shared(src: &Path, dst: &Path, stamp: &str) -> Result<Vec<(String, Link)>> {
    let mut names: Vec<String> = SHARED.iter().map(|s| s.to_string()).collect();
    if let Ok(rd) = std::fs::read_dir(src) {
        let mut md: Vec<String> = rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(".md") && !n.starts_with('.'))
            .collect();
        md.sort();
        names.extend(md);
    }
    let mut done = Vec::new();
    for n in names {
        let target = src.join(&n);
        if !target.exists() {
            continue;
        }
        let at = dst.join(&n);
        let state = match std::fs::read_link(&at) {
            Ok(t) if t == target => Link::Kept,
            Ok(_) => {
                std::fs::remove_file(&at)?;
                symlink(&target, &at)?;
                Link::Created
            }
            Err(_) if at.symlink_metadata().is_ok() => {
                let aside = dst.join(format!("{n}.diverged-{stamp}"));
                std::fs::rename(&at, &aside)?;
                symlink(&target, &at)?;
                Link::Replaced(aside)
            }
            Err(_) => {
                symlink(&target, &at)?;
                Link::Created
            }
        };
        done.push((n, state));
    }
    Ok(done)
}

#[cfg(unix)]
fn symlink(target: &Path, at: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, at)
        .with_context(|| format!("link {} → {}", at.display(), target.display()))
}

#[cfg(windows)]
fn symlink(target: &Path, at: &Path) -> Result<()> {
    let r = if target.is_dir() {
        std::os::windows::fs::symlink_dir(target, at)
    } else {
        std::os::windows::fs::symlink_file(target, at)
    };
    r.with_context(|| format!("link {} → {}", at.display(), target.display()))
}

/// User-scope MCP servers live in `.claude.json`, which is per account: start a new account
/// with the default one's, so the same tools are there.
fn seed_global_json(dir: &Path) -> Result<bool> {
    let path = global_json(dir);
    if path.exists() {
        return Ok(false);
    }
    let servers = std::fs::read_to_string(global_json(&default_dir()))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("mcpServers").cloned())
        .filter(|s| s.as_object().is_some_and(|o| !o.is_empty()));
    let Some(servers) = servers else {
        return Ok(false);
    };
    let v = serde_json::json!({ "mcpServers": servers });
    std::fs::write(&path, serde_json::to_string_pretty(&v)? + "\n")
        .with_context(|| format!("write {}", path.display()))?;
    Ok(true)
}

fn add(name: &str) -> Result<i32> {
    check_name(name)?;
    if name == DEFAULT_ACCOUNT {
        bail!("`default` is Claude Code's own ~/.claude; pick another name");
    }
    let dir = dir_of(name);
    let fresh = !dir.exists();
    create_private_dir(&dir)?;
    let links = link_shared(
        &default_dir(),
        &dir,
        &rma_core::protocol::now_ms().to_string(),
    )?;
    let seeded = seed_global_json(&dir)?;
    ensure_registered(name, &dir, &crate::install::our_bin());
    println!(
        "{} {} {}",
        ui::bold_cyan(if fresh { "added" } else { "repaired" }),
        ui::bold(name),
        ui::dim(&dir.display().to_string())
    );
    for (n, l) in &links {
        match l {
            Link::Created => println!("  {} share {n}", ui::dim("•")),
            Link::Kept => {}
            Link::Replaced(aside) => println!(
                "  {} {}",
                ui::warn_mark(),
                ui::yellow(&format!(
                    "{n} was this account's own copy: moved to {} and linked again",
                    aside.display()
                ))
            ),
        }
    }
    if seeded {
        println!(
            "  {} copy user MCP servers from ~/.claude.json",
            ui::dim("•")
        );
    }
    if !signed_in(&dir) {
        println!(
            "\nNext: {} and type {} in it.",
            ui::cyan(&format!("rma account run {name}")),
            ui::cyan("/login")
        );
    }
    Ok(0)
}

fn create_private_dir(dir: &Path) -> Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)
        .with_context(|| format!("create {}", dir.display()))
}

// ---------------------------------------------------------------- list

fn email(dir: &Path) -> Option<String> {
    let t = std::fs::read_to_string(global_json(dir)).ok()?;
    let v: Value = serde_json::from_str(&t).ok()?;
    v["oauthAccount"]["emailAddress"].as_str().map(String::from)
}

fn signed_in(dir: &Path) -> bool {
    dir.join(".credentials.json").is_file() || email(dir).is_some()
}

/// Account names: `default`, then the account directories, sorted.
pub fn names() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(rma_core::paths::accounts_dir())
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.path().is_dir())
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| valid_name(n))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v.insert(0, DEFAULT_ACCOUNT.into());
    v
}

fn broken_links(dir: &Path) -> usize {
    SHARED
        .iter()
        .filter(|n| default_dir().join(n).exists())
        .filter(|n| std::fs::read_link(dir.join(n)).is_err())
        .count()
}

fn list() -> Result<i32> {
    let current = rma_core::peers::current_account();
    for n in names() {
        let dir = dir_of(&n);
        let who = match (email(&dir), signed_in(&dir)) {
            (Some(e), _) => ui::bold(&e),
            (None, true) => ui::bold("signed in"),
            (None, false) => ui::yellow("not signed in"),
        };
        let broken = if n == DEFAULT_ACCOUNT {
            0
        } else {
            broken_links(&dir)
        };
        println!(
            "{} {:<12} {}  {}{}",
            if n == current {
                ui::ok_mark()
            } else {
                " ".into()
            },
            n,
            who,
            ui::dim(&dir.display().to_string()),
            if broken > 0 {
                format!(
                    "  {}",
                    ui::yellow(&format!(
                        "{broken} shared file(s) unlinked: rma account add {n}"
                    ))
                )
            } else {
                String::new()
            }
        );
    }
    Ok(0)
}

// ---------------------------------------------------------------- run / env

fn shq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub fn env_script(name: &str, dir: &Path, fish: bool) -> String {
    let d = shq(&dir.display().to_string());
    match (name == DEFAULT_ACCOUNT, fish) {
        (true, false) => format!("unset CLAUDE_CONFIG_DIR; export RMA_ACCOUNT={DEFAULT_ACCOUNT}\n"),
        (true, true) => {
            format!("set -e CLAUDE_CONFIG_DIR; set -gx RMA_ACCOUNT {DEFAULT_ACCOUNT}\n")
        }
        (false, false) => format!("export CLAUDE_CONFIG_DIR={d} RMA_ACCOUNT={}\n", shq(name)),
        (false, true) => format!(
            "set -gx CLAUDE_CONFIG_DIR {d}; set -gx RMA_ACCOUNT {}\n",
            shq(name)
        ),
    }
}

/// `--mcp-config` value that adds the peers server.
pub fn peers_mcp_config(rma: &Path) -> String {
    serde_json::json!({ "mcpServers": { rma_mcp::peers::SERVER_NAME: {
        "command": rma.display().to_string(), "args": ["mcp", "--peers"] } } })
    .to_string()
}

/// Arguments put before the user's own. `registered`: the account's config already has the
/// peers server (`--mcp-config` servers don't count for `--dangerously-load-development-channels`,
/// which then warns "no MCP server configured with that name").
pub fn claude_args(rma: &Path, channel: bool, registered: bool) -> Vec<String> {
    let mut v = Vec::new();
    if !registered {
        v.push("--mcp-config".to_string());
        v.push(peers_mcp_config(rma));
    }
    if channel {
        v.push("--dangerously-load-development-channels".into());
        v.push(format!("server:{}", rma_mcp::peers::SERVER_NAME));
    }
    v
}

/// Whether the account's `.claude.json` has the peers server pointing at `rma`.
pub fn is_registered(dir: &Path, rma: &Path) -> bool {
    std::fs::read_to_string(global_json(dir))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .is_some_and(|v| {
            let s = &v["mcpServers"][rma_mcp::peers::SERVER_NAME];
            s["command"].as_str() == Some(&*rma.display().to_string())
                && s["args"] == serde_json::json!(["mcp", "--peers"])
        })
}

fn claude_bin() -> std::ffi::OsString {
    std::env::var_os("RMA_CLAUDE_BIN")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "claude".into())
}

fn claude_for(name: &str, dir: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new(claude_bin());
    if name == DEFAULT_ACCOUNT {
        cmd.env_remove("CLAUDE_CONFIG_DIR");
    } else {
        cmd.env("CLAUDE_CONFIG_DIR", dir);
    }
    cmd
}

/// Registers the peers server as a user-scope MCP server of the account, with Claude Code's
/// own `claude mcp add` (it owns `.claude.json`). True when it is registered afterwards.
pub fn ensure_registered(name: &str, dir: &Path, rma: &Path) -> bool {
    if is_registered(dir, rma) {
        return true;
    }
    let quiet = |mut c: std::process::Command| {
        c.stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    // A stale entry (rma moved, older args) would make `add` fail.
    let mut rm = claude_for(name, dir);
    rm.args([
        "mcp",
        "remove",
        "--scope",
        "user",
        rma_mcp::peers::SERVER_NAME,
    ]);
    quiet(rm);
    let mut add = claude_for(name, dir);
    add.args([
        "mcp",
        "add",
        "--scope",
        "user",
        rma_mcp::peers::SERVER_NAME,
        "--",
    ])
    .arg(rma)
    .args(["mcp", "--peers"]);
    let ok = quiet(add) && is_registered(dir, rma);
    if ok {
        eprintln!(
            "rma: registered the {} MCP server for account {name} (sessions can message each other)",
            rma_mcp::peers::SERVER_NAME
        );
    }
    ok
}

fn launch(name: &str, channel: bool, args: &[String], cfg: &Config) -> Result<i32> {
    let dir = existing(name)?;
    let rma = crate::install::our_bin();
    // `default` is the user's own ~/.claude.json: never edited behind their back. There the
    // server comes through `--mcp-config`; a channel still works, Claude Code just warns.
    let registered = if name == DEFAULT_ACCOUNT {
        is_registered(&dir, &rma)
    } else {
        ensure_registered(name, &dir, &rma)
    };
    let mut cmd = claude_for(name, &dir);
    cmd.args(claude_args(&rma, channel, registered))
        .args(args)
        .env("RMA_ACCOUNT", name);
    if channel {
        cmd.env("RMA_PEERS_PUSH", "1");
    } else {
        cmd.env_remove("RMA_PEERS_PUSH");
    }
    // Same as the `claude` shell function from `rma setup`: through the proxy when set up.
    if !cfg.proxy.subagent_model.is_empty() && std::env::var_os("ANTHROPIC_BASE_URL").is_none() {
        let started = std::process::Command::new(crate::install::our_bin())
            .args(["proxy", "start"])
            .stdout(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if started {
            cmd.env("ANTHROPIC_BASE_URL", crate::proxy_cmd::base_url(cfg));
        }
    }
    exec(cmd, &claude_bin())
}

#[cfg(unix)]
fn exec(mut cmd: std::process::Command, bin: &std::ffi::OsStr) -> Result<i32> {
    use std::os::unix::process::CommandExt;
    let e = cmd.exec();
    bail!("cannot start {}: {e}", bin.to_string_lossy())
}

#[cfg(not(unix))]
fn exec(mut cmd: std::process::Command, bin: &std::ffi::OsStr) -> Result<i32> {
    let st = cmd
        .status()
        .with_context(|| format!("cannot start {}", bin.to_string_lossy()))?;
    Ok(st.code().unwrap_or(1))
}

// ---------------------------------------------------------------- remove

fn remove(name: &str, yes: bool) -> Result<i32> {
    check_name(name)?;
    if name == DEFAULT_ACCOUNT {
        bail!("`default` is Claude Code's own ~/.claude; rma never deletes it");
    }
    let dir = existing(name)?;
    if !yes {
        bail!(
            "this deletes {} (the account's sign-in and its own state; shared files stay). \
             Run again with --yes",
            dir.display()
        );
    }
    // `remove_dir_all` removes symlinks without following them: shared files stay.
    std::fs::remove_dir_all(&dir).with_context(|| format!("delete {}", dir.display()))?;
    println!("{} {name}", ui::bold_cyan("removed"));
    Ok(0)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn links_shared_entries_and_repairs_copies() {
        let t = tempfile::tempdir().unwrap();
        let (src, dst) = (t.path().join("src"), t.path().join("dst"));
        std::fs::create_dir_all(src.join("agents")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("settings.json"), "{}").unwrap();
        std::fs::write(src.join("CLAUDE.md"), "x").unwrap();
        std::fs::write(src.join(".credentials.json"), "secret").unwrap();
        std::fs::write(src.join("history.jsonl"), "").unwrap();

        let done = link_shared(&src, &dst, "1").unwrap();
        let names: Vec<_> = done.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["settings.json", "agents", "CLAUDE.md"]);
        assert!(done.iter().all(|(_, l)| *l == Link::Created));
        assert!(!dst.join(".credentials.json").exists());
        assert_eq!(std::fs::read_to_string(dst.join("CLAUDE.md")).unwrap(), "x");

        // Claude Code wrote settings.json atomically: the link became a file.
        std::fs::remove_file(dst.join("settings.json")).unwrap();
        std::fs::write(dst.join("settings.json"), "{\"own\":1}").unwrap();
        let done = link_shared(&src, &dst, "2").unwrap();
        assert_eq!(
            done[0].1,
            Link::Replaced(dst.join("settings.json.diverged-2"))
        );
        assert_eq!(done[1].1, Link::Kept);
        assert_eq!(
            std::fs::read_to_string(dst.join("settings.json")).unwrap(),
            "{}"
        );
    }

    #[test]
    fn env_scripts() {
        let d = Path::new("/d/accounts/work");
        assert_eq!(
            env_script("work", d, false),
            "export CLAUDE_CONFIG_DIR='/d/accounts/work' RMA_ACCOUNT='work'\n"
        );
        assert!(env_script("default", d, false).starts_with("unset CLAUDE_CONFIG_DIR"));
        assert!(env_script("work", d, true).starts_with("set -gx CLAUDE_CONFIG_DIR"));
    }

    #[test]
    fn claude_args_with_and_without_channel() {
        let a = claude_args(Path::new("/bin/rma"), false, false);
        assert_eq!(a[0], "--mcp-config");
        let v: Value = serde_json::from_str(&a[1]).unwrap();
        assert_eq!(
            v["mcpServers"]["rma-peers"]["args"],
            serde_json::json!(["mcp", "--peers"])
        );
        assert_eq!(a.len(), 2);
        let a = claude_args(Path::new("/bin/rma"), true, false);
        assert_eq!(
            a[2..],
            [
                "--dangerously-load-development-channels",
                "server:rma-peers"
            ]
        );
        // Registered in the account: no --mcp-config (the channel check ignores those).
        let a = claude_args(Path::new("/bin/rma"), true, true);
        assert_eq!(
            a,
            [
                "--dangerously-load-development-channels",
                "server:rma-peers"
            ]
        );
        assert!(claude_args(Path::new("/bin/rma"), false, true).is_empty());
    }

    #[test]
    fn registration_is_read_from_the_account_config() {
        let t = tempfile::tempdir().unwrap();
        let rma = Path::new("/bin/rma");
        assert!(!is_registered(t.path(), rma));
        let entry = |cmd: &str| {
            serde_json::json!({ "mcpServers": { "rma-peers": {
                "type": "stdio", "command": cmd, "args": ["mcp", "--peers"], "env": {} } } })
            .to_string()
        };
        std::fs::write(t.path().join(".claude.json"), entry("/old/rma")).unwrap();
        assert!(!is_registered(t.path(), rma), "stale path");
        std::fs::write(t.path().join(".claude.json"), entry("/bin/rma")).unwrap();
        assert!(is_registered(t.path(), rma));
    }
}
