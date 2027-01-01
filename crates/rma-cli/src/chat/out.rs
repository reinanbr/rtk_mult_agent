//! Where the chat's lines go. With the box open nothing may write to the terminal on its
//! own: lines are kept here and go out above the panel, in the same write as its next
//! frame. Without it (pipes, dumb terminals) they are printed at once, as they always were.

use std::fmt::Arguments;
use std::io::Write;
use std::sync::{Mutex, MutexGuard, PoisonError};

static KEPT: Mutex<Option<String>> = Mutex::new(None);

fn kept() -> MutexGuard<'static, Option<String>> {
    KEPT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keep lines from now on.
pub fn hold() {
    kept().get_or_insert_default();
}

/// Print directly again. What was kept and not taken yet.
pub fn release() -> String {
    kept().take().unwrap_or_default()
}

/// What was said since the last frame.
pub fn take() -> String {
    kept().as_mut().map(std::mem::take).unwrap_or_default()
}

pub fn line(a: Arguments) {
    if let Some(k) = kept().as_mut() {
        k.push_str(&format!("{a}\n"));
        return;
    }
    std::println!("{a}");
}

pub fn part(a: Arguments) {
    if let Some(k) = kept().as_mut() {
        k.push_str(&a.to_string());
        return;
    }
    std::print!("{a}");
    let _ = std::io::stdout().flush();
}

pub fn err(a: Arguments) {
    if let Some(k) = kept().as_mut() {
        k.push_str(&format!("{a}\n"));
        return;
    }
    std::eprintln!("{a}");
}

/// A bell or another sequence that shows nothing and leaves the cursor alone: it needs no
/// frame. Between two frames only, so from the chat's own thread.
pub fn signal(s: &str) {
    std::print!("{s}");
    let _ = std::io::stdout().flush();
}
