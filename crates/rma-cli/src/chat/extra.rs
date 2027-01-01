//! What the chat asks of the rest of the machine: the clipboard, the user's editor and
//! pager, notifications. And `/status`.

use super::{out, printable, ui};
use anyhow::{bail, Context, Result};
use crossterm::event::{self, Event};
use rma_collab::context::parse_reply;
use rma_collab::message::{Kind, USER};
use rma_collab::{store, Engine};
use rma_core::config::{AgentAccess, Notify};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

// ---------------------------------------------------------------- keys

/// Reads the keyboard, and leaves it alone while another program has the terminal.
#[derive(Default)]
pub struct Keys {
    paused: AtomicBool,
    reading: Mutex<()>,
}

/// Until it is dropped, nobody here reads the keyboard.
pub struct Paused<'a>(&'a Keys, #[allow(dead_code)] MutexGuard<'a, ()>);

impl Drop for Paused<'_> {
    fn drop(&mut self) {
        self.0.paused.store(false, Ordering::SeqCst);
    }
}

impl Keys {
    pub fn next(&self) -> std::io::Result<Event> {
        loop {
            if self.paused.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            let _reading = self.reading.lock().unwrap_or_else(PoisonError::into_inner);
            if event::poll(Duration::from_millis(250))? {
                return event::read();
            }
        }
    }

    pub fn pause(&self) -> Paused<'_> {
        self.paused.store(true, Ordering::SeqCst);
        Paused(
            self,
            self.reading.lock().unwrap_or_else(PoisonError::into_inner),
        )
    }
}

// ---------------------------------------------------------------- other programs

/// Run a program with `text` on its stdin. False: it is not there or it failed.
fn feed(cmd: &[&str], text: &str) -> bool {
    let child = Command::new(cmd[0])
        .args(&cmd[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return false;
    };
    let wrote = child
        .stdin
        .take()
        .is_some_and(|mut i| i.write_all(text.as_bytes()).is_ok());
    child.wait().is_ok_and(|s| s.success()) && wrote
}

fn set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty())
}

/// Most terminals drop a longer sequence.
const OSC52_LIMIT: usize = 74_000;

fn base64(b: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = c.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - c.len()));
        for i in 0..4 {
            out.push(if i <= c.len() {
                ABC[(n >> (18 - 6 * i)) as usize & 63] as char
            } else {
                '='
            });
        }
    }
    out
}

/// `/copy [id]`. What was done, in words.
pub fn copy(e: &Engine, id: Option<&str>) -> Result<String> {
    let m = match id {
        Some(id) => e.store.message(id)?,
        None => e
            .store
            .messages()?
            .into_iter()
            .rev()
            .find(|m| {
                m.sender != USER
                    && !matches!(m.kind, Kind::Draft | Kind::ContextUpdate | Kind::Error)
                    && !parse_reply(&m.content).0.trim().is_empty()
            })
            .context("no answer to copy yet")?,
    };
    let text = printable(parse_reply(&m.content).0.trim());
    let what = format!("{} ({} characters)", m.id, text.chars().count());
    // Over ssh the clipboard is on the other side: only the terminal reaches it.
    if !set("SSH_TTY") && !set("SSH_CONNECTION") {
        let mut tools: Vec<&[&str]> = vec![];
        if cfg!(target_os = "macos") {
            tools.push(&["pbcopy"]);
        } else if cfg!(windows) {
            tools.push(&["clip"]);
        } else {
            if set("WAYLAND_DISPLAY") {
                tools.push(&["wl-copy"]);
            }
            if set("DISPLAY") {
                tools.push(&["xclip", "-selection", "clipboard"]);
                tools.push(&["xsel", "--clipboard", "--input"]);
            }
        }
        if tools.iter().any(|t| feed(t, &text)) {
            return Ok(format!("copied {what}"));
        }
    }
    let code = base64(text.as_bytes());
    if !ui::enabled() || code.len() > OSC52_LIMIT {
        bail!(
            "no clipboard tool here (wl-copy, xclip, xsel): /show {}",
            m.id
        );
    }
    terminal(&format!("52;c;{code}"));
    Ok(format!(
        "sent {what} to the terminal's clipboard (not every terminal takes it)"
    ))
}

/// An OSC sequence, passed on by tmux.
fn terminal(osc: &str) {
    out::signal(&if set("TMUX") {
        format!("\x1bPtmux;\x1b\x1b]{osc}\x07\x1b\\")
    } else {
        format!("\x1b]{osc}\x07")
    });
}

/// Call the user back. `what` says nothing of the conversation: notifications are kept and
/// shown on locked screens.
pub fn call(how: Notify, what: &'static str) {
    if how == Notify::Off {
        return;
    }
    out::signal("\x07");
    if how == Notify::Bell {
        return;
    }
    // Its own thread: a notification service that hangs must not hold the chat.
    if !set("SSH_TTY") && (cfg!(target_os = "macos") || set("DISPLAY") || set("WAYLAND_DISPLAY")) {
        std::thread::spawn(move || {
            if cfg!(target_os = "macos") {
                let s = format!("display notification \"{what}\" with title \"rma\"");
                feed(&["osascript", "-e", &s], "");
            } else {
                feed(&["notify-send", "--app-name=rma", "rma", what], "");
            }
        });
        return;
    }
    terminal(&format!("9;rma: {what}"));
}

/// A program of the user's choice, with its arguments.
fn chosen(names: &[&str], default: &str) -> Vec<String> {
    let v = names
        .iter()
        .find_map(|n| std::env::var(n).ok().filter(|v| !v.trim().is_empty()));
    let v = v.unwrap_or_else(|| default.into());
    v.split_whitespace().map(String::from).collect()
}

/// `text` as the user leaves it in `$VISUAL` or `$EDITOR`.
pub fn edit(dir: &Path, text: &str) -> Result<String> {
    let default = if cfg!(windows) { "notepad" } else { "vi" };
    let cmd = chosen(&["VISUAL", "EDITOR"], default);
    std::fs::create_dir_all(dir)?;
    let p = dir.join(format!("message-{}.md", std::process::id()));
    let _ = std::fs::remove_file(&p);
    super::write_private(&p, text)?;
    let r = Command::new(&cmd[0])
        .args(&cmd[1..])
        .arg(&p)
        .status()
        .with_context(|| format!("cannot run {}", cmd[0]));
    let new = std::fs::read_to_string(&p);
    let _ = std::fs::remove_file(&p);
    if !r?.success() {
        bail!("{} failed: what was written stays as it was", cmd[0]);
    }
    Ok(new?.trim_end().to_string())
}

/// The conversation as text, with everything said in it.
pub fn transcript(e: &Engine) -> Result<String> {
    let ms = e.store.messages()?;
    let all: Vec<String> = ms.iter().map(store::markdown_message).collect();
    Ok(printable(&all.join("\n")))
}

pub fn page(text: &str) -> Result<()> {
    let cmd = chosen(&["PAGER"], if cfg!(windows) { "more" } else { "less" });
    let mut c = Command::new(&cmd[0]);
    c.args(&cmd[1..]);
    if cmd.len() == 1 && cmd[0] == "less" {
        // The end first: that is what was just said.
        c.args(["-R", "+G"]);
    }
    let mut child = c
        .stdin(Stdio::piped())
        .spawn()
        .with_context(|| format!("cannot run {}", cmd[0]))?;
    if let Some(mut i) = child.stdin.take() {
        // Left before the end: no error.
        let _ = i.write_all(text.as_bytes());
    }
    child.wait()?;
    Ok(())
}

// ---------------------------------------------------------------- /status

/// "38%", or the size where the window is not known.
pub fn context((used, window): &(u64, Option<u64>)) -> String {
    match window {
        Some(w) if *w > 0 => format!("{}%", (used * 100 / w).min(100)),
        _ => ui::human(*used),
    }
}

pub fn status(e: &Engine, sizes: Option<&BTreeMap<String, (u64, Option<u64>)>>) -> Result<String> {
    let m = e.store.meta()?;
    let known = e.config().resolved_agents()?;
    let mut out = format!(
        "{} {}\n  mode {} · {} messages · {} tokens",
        ui::bold("conversation"),
        m.id,
        super::mode_name(m.mode),
        e.store.messages()?.len(),
        ui::human(e.store.total_usage()?.total())
    );
    if let Some(p) = &m.project {
        out.push_str(&format!("\n  project {}", printable(&super::short(p))));
    }
    if let Some(r) = &m.run {
        out.push_str(&format!(
            "\n  last work: {} {}/{}, {}",
            super::mode_name(r.mode),
            r.round,
            r.max_rounds,
            format!("{:?}", r.status).to_lowercase()
        ));
    }
    for (a, model, from) in e.models()? {
        let st = e.store.agent(&a)?;
        let may = match known.get(&a).map(|c| c.access) {
            Some(AgentAccess::Full) => "reads, edits and runs commands",
            Some(AgentAccess::Read) => "reads files",
            _ => "text only",
        };
        out.push_str(&format!(
            "\n{} {} {}\n  {may}{}",
            super::tint(&a, &format!("● {a}")),
            printable(&model.label()),
            ui::dim(&format!("({from})")),
            if a == "codex" && m.network {
                ", network allowed"
            } else {
                ""
            },
        ));
        out.push_str(&format!(
            "\n  {} turns · {} tokens in ({} cached), {} out",
            st.turns,
            ui::human(st.usage.input),
            ui::human(st.usage.cached),
            ui::human(st.usage.output)
        ));
        // Only what its CLI told: no guess at a window.
        if let Some(c) = sizes.and_then(|s| s.get(&a)) {
            out.push_str(&format!(" · context {}", context(c)));
        }
        if let Some(s) = &st.native_session {
            out.push_str(&format!("\n  session {}", printable(s)));
        }
    }
    let waits = e.queued().len();
    if waits > 0 {
        out.push_str(&format!("\n{waits} waiting to be read"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_as_everyone_writes_it() {
        for (a, b) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("é!", "w6kh"),
        ] {
            assert_eq!(base64(a.as_bytes()), b);
        }
    }

    #[test]
    fn a_context_is_a_share_only_when_the_window_is_known() {
        assert_eq!(context(&(38, Some(100))), "38%");
        assert_eq!(context(&(48_200, None)), "48.2k");
        assert_eq!(context(&(5, Some(0))), "5");
    }
}
