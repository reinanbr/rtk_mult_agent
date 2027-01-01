#![cfg(target_os = "linux")]
//! The chat in a real terminal (a pty), drawn on an emulated one. Stand-ins for the CLIs.
use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};
use rustix::termios::{tcgetattr, tcsetwinsize, LocalModes, Winsize};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ROWS: u16 = 40;
const COLS: u16 = 100;

struct Term {
    rma: Child,
    pty: File,
    got: Arc<Mutex<Vec<u8>>>,
}

fn screen_of(bytes: &[u8]) -> String {
    let n = |x| std::num::NonZero::new(x).unwrap();
    let mut p = vt100::Parser::new(n(ROWS), n(COLS), 0);
    p.process(bytes);
    p.screen().contents()
}

impl Term {
    /// `claude`: what the stand-in does after it read its prompt.
    fn open(root: &Path, claude: &str) -> Term {
        let bin = root.join("claude");
        let log = "cat >> \"$RMA_HOME/prompts\"; echo ==== >> \"$RMA_HOME/prompts\"";
        fs::write(&bin, format!("#!/bin/sh\n{log}\n{claude}\n")).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        let pty = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&pty).unwrap();
        unlockpt(&pty).unwrap();
        let size = Winsize {
            ws_row: ROWS,
            ws_col: COLS,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        tcsetwinsize(&pty, size).unwrap();
        let name = ptsname(&pty, vec![]).unwrap();
        let side = || {
            let p = Path::new(name.to_str().unwrap());
            File::options().read(true).write(true).open(p).unwrap()
        };
        let rma = Command::new(env!("CARGO_BIN_EXE_rma"))
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .env("HOME", root)
            .env("RMA_HOME", root)
            .env("TERM", "xterm-256color")
            .env("EDITOR", root.join("editor"))
            .env("PAGER", root.join("pager"))
            .current_dir(root)
            .args(["chat", "--agents", "claude", "--mode", "independent"])
            .stdin(side())
            .stdout(side())
            .stderr(side())
            .spawn()
            .unwrap();
        let pty = File::from(pty);
        let got = Arc::new(Mutex::new(vec![]));
        let (mut from, to) = (pty.try_clone().unwrap(), got.clone());
        std::thread::spawn(move || {
            let mut b = [0; 4096];
            while let Ok(n @ 1..) = from.read(&mut b) {
                to.lock().unwrap().extend_from_slice(&b[..n]);
            }
        });
        let mut t = Term { rma, pty, got };
        t.until("what do you want done?");
        t
    }

    fn raw(&self) -> Vec<u8> {
        self.got.lock().unwrap().clone()
    }

    fn screen(&self) -> String {
        screen_of(&self.raw())
    }

    fn until(&mut self, what: &str) -> String {
        let start = Instant::now();
        loop {
            let s = self.screen();
            if s.contains(what) {
                return s;
            }
            assert!(
                start.elapsed() < Duration::from_secs(15),
                "no {what:?} in:\n{s}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn write(&mut self, keys: &str) {
        self.pty.write_all(keys.as_bytes()).unwrap();
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        let _ = self.rma.kill();
        let _ = self.rma.wait();
    }
}

/// Works until `go` is there, then answers with the number of its turn.
const WORKS: &str = r#"
printf '%s\n' '{"type":"system","subtype":"init","session_id":"s1","model":"m"}'
printf '%s\n' '{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo test"}}]}}'
printf '%s\n' '{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"LIVE_WORDS of it "}}}'
n=$(grep -c ==== "$RMA_HOME/prompts")
while [ ! -f "$RMA_HOME/go$n" ]; do sleep 0.05; done
printf '%s\n' '{"type":"user","parent_tool_use_id":null,"message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"boom","is_error":true}]}}'
printf '%s\n' '{"type":"result","session_id":"s1","result":"ANSWER_'$n'","usage":{"input_tokens":1,"output_tokens":1}}'
"#;

#[test]
fn what_is_written_during_work_waits_in_sight_and_can_be_changed() {
    let d = tempfile::tempdir().unwrap();
    let mut t = Term::open(d.path(), WORKS);
    t.write("first thing\r");
    let s = t.until("LIVE_WORDS");
    assert!(s.contains("Running cargo test") && s.contains("esc to interrupt"));
    t.write("secnd thing\r");
    t.until("waits: secnd thing");
    // ↑ takes it back into the box; what goes is what it is changed to.
    t.write("\x1b[A");
    t.until("› secnd thing");
    assert!(!t.screen().contains("waits:"));
    t.write("\x15second thing\r");
    t.until("waits: second thing");
    fs::write(d.path().join("go1"), "").unwrap();
    // Nobody read it during the first turn: it begins another.
    t.until("ANSWER_1");
    t.until("LIVE_WORDS");
    fs::write(d.path().join("go2"), "").unwrap();
    let s = t.until("ANSWER_2");
    // The answer went to the conversation once, and its live copy is gone.
    assert_eq!(s.matches("ANSWER_1").count(), 1, "{s}");
    assert!(!s.contains("LIVE_WORDS") && !s.contains("waits:"), "{s}");
    let prompts = fs::read_to_string(d.path().join("prompts")).unwrap();
    assert!(prompts.contains("second thing") && !prompts.contains("secnd"));
    // Nothing was erased before being drawn again.
    let raw = t.raw();
    assert!(!String::from_utf8_lossy(&raw).contains("\x1b[J"));
}

#[test]
fn a_stop_gives_back_what_waited() {
    let d = tempfile::tempdir().unwrap();
    let mut t = Term::open(d.path(), WORKS);
    t.write("first thing\r");
    t.until("LIVE_WORDS");
    t.write("not read\r");
    t.until("waits: not read");
    t.write("\x1b");
    let s = t.until("› not read");
    assert!(!s.contains("waits:"), "{s}");
}

#[test]
fn commands_answer_above_the_box_and_a_signal_restores_the_terminal() {
    let d = tempfile::tempdir().unwrap();
    fs::write(d.path().join("go1"), "").unwrap();
    let mut t = Term::open(d.path(), WORKS);
    t.write("first thing\r");
    t.until("ANSWER_1");
    t.write("/status\r");
    let s = t.until("session s1");
    assert!(
        s.contains("reads, edits and runs commands") && s.contains("1 turns"),
        "{s}"
    );
    // No clipboard tool here: the terminal is asked to take it ("ANSWER_1" in base64).
    t.write("/copy\r");
    t.until("terminal's clipboard");
    let raw = String::from_utf8_lossy(&t.raw()).into_owned();
    assert!(raw.contains("\x1b]52;c;QU5TV0VSXzE=\x07"));
    t.write("/statusline conversation\r");
    t.write("/focus\r");
    let s = t.until("only your request");
    assert!(s.contains("? for shortcuts"), "{s}");
    let raw_mode = |t: &Term| {
        let m = tcgetattr(&t.pty).unwrap().local_modes;
        !m.contains(LocalModes::ICANON)
    };
    assert!(raw_mode(&t));
    let pid = t.rma.id().to_string();
    Command::new("kill").args(["-TERM", &pid]).status().unwrap();
    t.rma.wait().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(!raw_mode(&t), "line input is back");
    let raw = String::from_utf8_lossy(&t.raw()).into_owned();
    assert!(raw.contains("\x1b[?25h\x1b[?2004l"));
}

#[test]
fn an_editor_and_a_pager_get_the_terminal_and_give_it_back() {
    let d = tempfile::tempdir().unwrap();
    let tool = |name: &str, body: &str| {
        let p = d.path().join(name);
        fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
    };
    // Each reads a line from the terminal: nobody else may take it.
    tool(
        "editor",
        "echo EDITOR_OPEN; read x; printf ' and %s' \"$x\" >> \"$1\"",
    );
    tool(
        "pager",
        "cat > \"$RMA_HOME/paged\"; echo PAGER_OPEN; read x < /dev/stderr; echo \"left $x\"",
    );
    fs::write(d.path().join("go1"), "").unwrap();
    let mut t = Term::open(d.path(), WORKS);
    t.write("written here\x07");
    t.until("EDITOR_OPEN");
    t.write("there\n");
    t.until("› written here and there");
    t.write("\r");
    t.until("ANSWER_1");
    t.write("/transcript\r");
    t.until("PAGER_OPEN");
    t.write("now\n");
    t.until("left now");
    t.write("typed after");
    t.until("› typed after");
    let paged = fs::read_to_string(d.path().join("paged")).unwrap();
    assert!(paged.contains("written here and there") && paged.contains("ANSWER_1"));
}
