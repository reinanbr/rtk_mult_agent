//! `rma setup`: everything in one command, once per machine.
//!
//! 1. the global Claude Code hook (`init --global`);
//! 2. `[proxy] subagent_model` / `subagent_effort` in the rma config (subagents on Haiku);
//! 3. a `claude` shell function that starts the proxy and sends Claude Code through it;
//! 4. opt-in (`--allow-reads`): allow rules for read-only commands, so their calls can be
//!    served from the shared cache (see [`crate::settings::READ_ONLY_ALLOW`]).
//!
//! Every line it adds is marked, so `rma setup --undo` removes exactly what it added.

use crate::{install, proxy_cmd, ui};
use anyhow::{Context, Result};
use rma_core::Config;
use std::path::{Path, PathBuf};

pub const SUBAGENT_MODEL: &str = "claude-haiku-5-5";
pub const SUBAGENT_EFFORT: &str = "low";

/// Suffix on every config line `rma setup` writes.
const MARK: &str = "# rma setup";
/// Shell rc block markers.
const BEGIN: &str = "# >>> rma setup >>>";
const END: &str = "# <<< rma setup <<<";

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
    /// Don't touch any shell file.
    None,
}

pub struct Opts {
    pub undo: bool,
    pub dry_run: bool,
    pub no_proxy: bool,
    pub shell: Option<Shell>,
    pub allow_reads: bool,
}

// ---------------------------------------------------------------- config text

/// `[proxy]` header line? (ignores spaces and a trailing comment)
fn is_header(line: &str, name: &str) -> bool {
    let l = line.split('#').next().unwrap_or("").trim();
    l == format!("[{name}]")
}

fn is_any_header(line: &str) -> bool {
    line.trim_start().starts_with('[')
}

fn key_of(line: &str) -> Option<&str> {
    let l = line.trim_start();
    if l.starts_with('#') || l.starts_with('[') {
        return None;
    }
    let (k, _) = l.split_once('=')?;
    Some(k.trim())
}

/// Adds the subagent keys to `[proxy]` (creating the table if needed). Keys already set
/// by the user are left alone. `None` when there is nothing to add.
pub fn config_add(text: &str, model: &str, effort: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let wanted = [("subagent_model", model), ("subagent_effort", effort)];
    let Some(h) = lines.iter().position(|l| is_header(l, "proxy")) else {
        let mut out = text.to_string();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("[proxy]  {MARK}\n"));
        for (k, v) in wanted {
            out.push_str(&format!("{k} = \"{v}\"  {MARK}\n"));
        }
        return Some(out);
    };
    let end = lines[h + 1..]
        .iter()
        .position(|l| is_any_header(l))
        .map_or(lines.len(), |p| h + 1 + p);
    let present: Vec<&str> = lines[h + 1..end].iter().filter_map(|l| key_of(l)).collect();
    let missing: Vec<String> = wanted
        .iter()
        .filter(|(k, _)| !present.contains(k))
        .map(|(k, v)| format!("{k} = \"{v}\"  {MARK}"))
        .collect();
    if missing.is_empty() {
        return None;
    }
    let mut out: Vec<String> = lines[..=h].iter().map(|s| s.to_string()).collect();
    out.extend(missing);
    out.extend(lines[h + 1..].iter().map(|s| s.to_string()));
    Some(out.join("\n") + "\n")
}

/// Removes the lines `config_add` wrote. A `[proxy]` header it wrote is kept (unmarked)
/// when the user has added keys under it since. `None` when nothing was ours.
pub fn config_remove(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let ours = |l: &str| l.trim_end().ends_with(MARK);
    if !lines.iter().any(|l| ours(l)) {
        return None;
    }
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for (i, l) in lines.iter().enumerate() {
        if !ours(l) {
            out.push(l.to_string());
        } else if is_any_header(l) {
            let users_keys = lines[i + 1..]
                .iter()
                .take_while(|n| !is_any_header(n))
                .any(|n| key_of(n).is_some() && !ours(n));
            if users_keys {
                out.push(l.trim_end().trim_end_matches(MARK).trim_end().to_string());
            }
        }
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    Some(if out.is_empty() {
        String::new()
    } else {
        out.join("\n") + "\n"
    })
}

// ---------------------------------------------------------------- shell text

/// The `claude` wrapper for one shell.
pub fn shell_function(shell: Shell, rma: &Path, url: &str) -> String {
    let rma = rma.display();
    match shell {
        Shell::Fish => format!(
            "function claude --wraps claude --description 'Claude Code through the rma proxy'\n    \
             \"{rma}\" proxy start >/dev/null; and ANTHROPIC_BASE_URL={url} command claude $argv\nend"
        ),
        _ => format!(
            "claude() {{ \"{rma}\" proxy start >/dev/null && ANTHROPIC_BASE_URL={url} command claude \"$@\"; }}"
        ),
    }
}

fn block(body: &str) -> String {
    format!(
        "{BEGIN}\n# Claude Code through the rma proxy (subagents on a cheaper model). \
         Remove with `rma setup --undo`.\n{body}\n{END}\n"
    )
}

/// Puts the block in `text`, replacing an earlier one. `None` when already identical.
pub fn shell_upsert(text: &str, body: &str) -> Option<String> {
    let new = block(body);
    let out = match (text.find(BEGIN), text.find(END)) {
        (Some(b), Some(e)) if e > b => {
            let e = e + END.len();
            let e = if text[e..].starts_with('\n') {
                e + 1
            } else {
                e
            };
            format!("{}{new}{}", &text[..b], &text[e..])
        }
        _ => {
            let mut out = text.to_string();
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&new);
            out
        }
    };
    (out != text).then_some(out)
}

/// Removes the block (and the blank line `shell_upsert` put before it). `None` when absent.
pub fn shell_remove(text: &str) -> Option<String> {
    let (b, e) = match (text.find(BEGIN), text.find(END)) {
        (Some(b), Some(e)) if e > b => (b, e + END.len()),
        _ => return None,
    };
    let e = if text[e..].starts_with('\n') {
        e + 1
    } else {
        e
    };
    let mut head = text[..b].to_string();
    if head.ends_with("\n\n") {
        head.pop();
    }
    Some(format!("{head}{}", &text[e..]))
}

// ---------------------------------------------------------------- paths

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn detect_shell() -> Shell {
    let sh = std::env::var("SHELL").unwrap_or_default();
    match Path::new(&sh).file_name().and_then(|n| n.to_str()) {
        Some("bash") => Shell::Bash,
        Some("zsh") => Shell::Zsh,
        Some("fish") => Shell::Fish,
        _ => Shell::None,
    }
}

fn rc_file(shell: Shell) -> Option<PathBuf> {
    match shell {
        Shell::Bash => Some(home().join(".bashrc")),
        Shell::Zsh => Some(
            std::env::var_os("ZDOTDIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(home)
                .join(".zshrc"),
        ),
        Shell::Fish => Some(
            std::env::var_os("XDG_CONFIG_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home().join(".config"))
                .join("fish/conf.d/rma.fish"),
        ),
        Shell::None => None,
    }
}

fn read(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

fn write(path: &Path, text: &str) -> Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).with_context(|| format!("create {}", d.display()))?;
    }
    std::fs::write(path, text).with_context(|| format!("write {}", path.display()))
}

// ---------------------------------------------------------------- command

fn section(name: &str, path: &Path) {
    println!(
        "{} {}",
        ui::bold_cyan(name),
        ui::dim(&path.display().to_string())
    );
}

fn line(verb: &str, what: &str) {
    println!(
        "  {} {}",
        ui::dim("•"),
        ui::plan_line(&format!("{verb} {what}"))
    );
}

fn unchanged(why: &str) {
    println!("  {} {}", ui::ok_mark(), ui::dim(why));
}

pub fn run(o: Opts) -> Result<i32> {
    let title = if o.undo {
        "rma setup --undo"
    } else {
        "rma setup"
    };
    let tag = if o.dry_run {
        format!("  {}", ui::yellow("dry run, nothing written"))
    } else {
        String::new()
    };
    println!("{}{tag}\n", ui::bold(title));
    let shell = o.shell.unwrap_or_else(detect_shell);
    if o.undo {
        undo(&o)
    } else {
        setup(&o, shell)
    }
}

fn setup(o: &Opts, shell: Shell) -> Result<i32> {
    let project = install::project_root(&std::env::current_dir()?);
    let plan = install::init(
        install::Scope::Global,
        &project,
        &install::our_hook_command(),
        o.dry_run,
    )?;
    crate::print_plan("1. hook", &plan, o.dry_run);
    allow_reads_step(o, &project)?;
    if crate::codex::present() {
        println!();
        crate::print_plan(
            "1c. codex hook",
            &crate::codex::install(o.dry_run)?,
            o.dry_run,
        );
    }

    if o.no_proxy {
        println!(
            "\n{} {}",
            ui::dim("2–3. proxy"),
            ui::dim("skipped (--no-proxy)")
        );
        return finish(o, shell, false);
    }

    println!();
    let cfg_path = rma_core::paths::config_file();
    section("2. config", &cfg_path);
    let before = read(&cfg_path)?;
    let mut config_changed = false;
    match config_add(&before, SUBAGENT_MODEL, SUBAGENT_EFFORT) {
        None => {
            unchanged("[proxy] subagent_model and subagent_effort already set (kept as they are)")
        }
        Some(after) => {
            for l in after.lines().filter(|l| l.ends_with(MARK)) {
                line("add", l.trim_end_matches(MARK).trim_end());
            }
            if !o.dry_run {
                write(&cfg_path, &after)?;
                if let Err(e) = Config::load_from(&cfg_path) {
                    write(&cfg_path, &before)?;
                    anyhow::bail!(
                        "the config no longer loads after adding [proxy] keys, restored it: {e:#}"
                    );
                }
            }
            config_changed = true;
        }
    }

    println!();
    let cfg = Config::load_or_default();
    let url = proxy_cmd::base_url(&cfg);
    match rc_file(shell) {
        None => {
            println!("{}", ui::bold_cyan("3. shell"));
            println!(
                "  {} {}",
                ui::warn_mark(),
                ui::yellow(
                    "shell not detected (bash, zsh or fish); add this to your shell startup file:"
                )
            );
            println!(
                "    {}",
                ui::cyan(&shell_function(Shell::Bash, &install::our_bin(), &url))
            );
        }
        Some(rc) => {
            section("3. shell", &rc);
            let before = read(&rc)?;
            let body = shell_function(shell, &install::our_bin(), &url);
            match shell_upsert(&before, &body) {
                None => unchanged("`claude` already goes through the proxy"),
                Some(after) => {
                    line(
                        "add",
                        "`claude` function: starts the proxy, then runs Claude Code through it",
                    );
                    if !o.dry_run {
                        write(&rc, &after)?;
                    }
                }
            }
        }
    }
    finish(
        o,
        shell,
        config_changed && proxy_cmd::health(&cfg.proxy.listen).is_some(),
    )
}

/// Step 1b: read-only allow rules (opt-in), or a hint that they exist.
fn allow_reads_step(o: &Opts, project: &Path) -> Result<()> {
    println!();
    if !o.allow_reads {
        println!(
            "{} {}",
            ui::dim("1b. read-only rules"),
            ui::dim("skipped (--allow-reads lets the cache serve git status, rg, cat, …)")
        );
        return Ok(());
    }
    let plan = install::allow_reads(project, o.dry_run)?;
    crate::print_plan("1b. read-only rules", &plan, o.dry_run);
    if !plan.changes.is_empty() {
        println!(
            "  {} {}",
            ui::warn_mark(),
            ui::yellow("Claude Code runs these without asking, also on files outside the project")
        );
    }
    Ok(())
}

fn finish(o: &Opts, shell: Shell, restart_proxy: bool) -> Result<i32> {
    println!();
    if restart_proxy {
        println!(
            "  {} {}",
            ui::warn_mark(),
            ui::yellow(
                "a proxy is already running with the old config: `rma proxy stop` once \
                 (the next `claude` starts it again)"
            )
        );
    }
    if o.dry_run {
        println!("  {} {}", ui::dim("→"), ui::dim("run `rma setup` to apply"));
        return Ok(0);
    }
    let reload = match rc_file(shell) {
        Some(rc) if shell != Shell::Fish && !o.no_proxy => {
            format!("open a new terminal (or `source {}`)", rc.display())
        }
        _ => "open a new terminal".to_string(),
    };
    println!("  {} {}", ui::ok_mark(), ui::bold_green("all set"));
    println!(
        "  {} {reload}, then just run {} in any project",
        ui::dim("→"),
        ui::bold("claude")
    );
    println!(
        "  {} see the savings with {}  {}",
        ui::dim("→"),
        ui::bold("rma gain"),
        ui::dim("· undo everything: rma setup --undo")
    );
    Ok(0)
}

fn undo(o: &Opts) -> Result<i32> {
    let project = install::project_root(&std::env::current_dir()?);
    match install::uninstall(install::Scope::Global, &project, o.dry_run) {
        Ok(plan) => crate::print_plan("1. hook", &plan, o.dry_run),
        Err(e) => {
            println!("{}", ui::bold_cyan("1. hook"));
            println!("  {} {}", ui::warn_mark(), ui::yellow(&format!("{e:#}")));
        }
    }
    if crate::codex::hooks_file().exists() {
        println!();
        match crate::codex::uninstall(o.dry_run) {
            Ok(plan) => crate::print_plan("1c. codex hook", &plan, o.dry_run),
            Err(e) => println!("  {} {}", ui::warn_mark(), ui::yellow(&format!("{e:#}"))),
        }
    }

    println!();
    let cfg_path = rma_core::paths::config_file();
    section("2. config", &cfg_path);
    let before = read(&cfg_path)?;
    match config_remove(&before) {
        None => unchanged("nothing added by rma setup"),
        Some(after) => {
            for l in before.lines().filter(|l| l.trim_end().ends_with(MARK)) {
                line("remove", l.trim_end().trim_end_matches(MARK).trim_end());
            }
            if !o.dry_run {
                if after.is_empty() {
                    std::fs::remove_file(&cfg_path)?;
                } else {
                    write(&cfg_path, &after)?;
                }
            }
        }
    }

    println!();
    // Look in every shell's file: the block may have been added from another shell.
    let mut any = false;
    for sh in [Shell::Bash, Shell::Zsh, Shell::Fish] {
        let Some(rc) = rc_file(sh) else { continue };
        let before = read(&rc)?;
        if let Some(after) = shell_remove(&before) {
            any = true;
            section("3. shell", &rc);
            line("remove", "`claude` function");
            if !o.dry_run {
                if after.trim().is_empty() && sh == Shell::Fish {
                    std::fs::remove_file(&rc)?;
                } else {
                    write(&rc, &after)?;
                }
            }
        }
    }
    if !any {
        println!("{}", ui::bold_cyan("3. shell"));
        unchanged("no `claude` function from rma setup");
    }

    println!();
    if o.dry_run {
        println!(
            "  {} {}",
            ui::dim("→"),
            ui::dim("run `rma setup --undo` to apply")
        );
    } else {
        println!("  {} {}", ui::ok_mark(), ui::bold_green("removed"));
        println!(
            "  {} {}",
            ui::dim("→"),
            ui::dim("open a new terminal so `claude` is the plain command again; `rma proxy stop` stops the proxy")
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: &str = SUBAGENT_MODEL;
    const E: &str = SUBAGENT_EFFORT;

    #[test]
    fn config_add_to_empty_file_and_undo() {
        let a = config_add("", M, E).unwrap();
        assert!(a.starts_with("[proxy]  # rma setup\n"));
        assert!(a.contains("subagent_model = \"claude-haiku-5-5\"  # rma setup"));
        assert_eq!(config_add(&a, M, E), None, "idempotent");
        assert_eq!(config_remove(&a).unwrap(), "");
    }

    #[test]
    fn config_add_appends_a_table_and_undo_restores_bytes() {
        let orig = "[cache]\nenabled = true\n";
        let a = config_add(orig, M, E).unwrap();
        assert!(a.starts_with(orig));
        assert_eq!(config_remove(&a).unwrap(), orig);
    }

    #[test]
    fn config_add_into_existing_proxy_keeps_user_keys() {
        let orig = "[proxy]\nlisten = \"127.0.0.1:9999\"\nsubagent_effort = \"medium\"\n\n[cache]\nenabled = true\n";
        let a = config_add(orig, M, E).unwrap();
        assert!(a.contains("subagent_model = \"claude-haiku-5-5\"  # rma setup"));
        assert!(
            a.contains("subagent_effort = \"medium\"\n"),
            "user value kept"
        );
        assert!(!a.contains("subagent_effort = \"low\""));
        assert_eq!(config_remove(&a).unwrap(), orig);
    }

    #[test]
    fn config_untouched_when_user_set_both() {
        let orig = "[proxy]\nsubagent_model = \"\"\nsubagent_effort = \"\"\n";
        assert_eq!(config_add(orig, M, E), None);
        assert_eq!(config_remove(orig), None);
    }

    #[test]
    fn config_remove_keeps_our_header_when_user_added_keys() {
        let a = config_add("", M, E).unwrap() + "listen = \"127.0.0.1:1\"\n";
        let r = config_remove(&a).unwrap();
        assert_eq!(r, "[proxy]\nlisten = \"127.0.0.1:1\"\n");
    }

    #[test]
    fn config_result_parses_as_toml_config() {
        let orig = "[proxy]\nlisten = \"127.0.0.1:8788\"\n";
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        for text in [
            config_add("", M, E).unwrap(),
            config_add(orig, M, E).unwrap(),
        ] {
            std::fs::write(&p, &text).unwrap();
            let c = Config::load_from(&p).unwrap();
            assert_eq!(c.proxy.subagent_model, M);
            assert_eq!(c.proxy.subagent_effort, E);
        }
    }

    #[test]
    fn shell_block_round_trip() {
        let rc = "export PATH=$HOME/bin:$PATH\n";
        let f = shell_function(Shell::Bash, Path::new("/x/rma"), "http://127.0.0.1:8788");
        let a = shell_upsert(rc, &f).unwrap();
        assert!(a.starts_with(rc));
        assert!(a.contains("claude() { \"/x/rma\" proxy start >/dev/null && ANTHROPIC_BASE_URL=http://127.0.0.1:8788 command claude \"$@\"; }"));
        assert_eq!(shell_upsert(&a, &f), None, "idempotent");
        assert_eq!(shell_remove(&a).unwrap(), rc);
        assert_eq!(shell_remove(rc), None);
    }

    #[test]
    fn shell_block_is_replaced_in_place() {
        let a = shell_upsert("a\n", "old()").unwrap() + "b\n";
        let b = shell_upsert(&a, "new()").unwrap();
        assert!(b.contains("new()") && !b.contains("old()"));
        assert!(b.starts_with("a\n") && b.ends_with("b\n"));
        assert_eq!(b.matches(BEGIN).count(), 1);
    }

    #[test]
    fn fish_function_syntax() {
        let f = shell_function(Shell::Fish, Path::new("/x/rma"), "http://h:1");
        assert!(f.starts_with("function claude --wraps claude"));
        assert!(f.contains("; and ANTHROPIC_BASE_URL=http://h:1 command claude $argv"));
        assert!(f.ends_with("\nend"));
    }
}
