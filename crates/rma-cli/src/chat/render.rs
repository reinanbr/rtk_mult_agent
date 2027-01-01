//! Turns a panel into the bytes that bring the terminal from the last one to it, without
//! ever showing it empty: what didn't change is not touched, what changed is written over.
//!
//! The panel stays in the normal screen, under the terminal's own scrollback, so its
//! position is unknown: every move is relative to where the cursor was left.

use std::fmt::Write;
use unicode_width::UnicodeWidthChar;

/// Columns of a line without its color codes.
pub fn visible(l: &str) -> usize {
    cells(l).iter().map(|c| c.wide).sum()
}

/// Rows a line takes in a terminal `cols` wide, and the column it ends at. A wide
/// character that doesn't fit at the edge goes to the next row.
fn lay(l: &str, cols: usize) -> (usize, usize) {
    let (mut rows, mut col) = (1, 0);
    for c in cells(l) {
        if col + c.wide > cols {
            (rows, col) = (rows + 1, 0);
        }
        col += c.wide;
    }
    (rows, col)
}

/// A character with what combines with it, and the color codes in force there.
#[derive(Debug, PartialEq, Clone)]
struct Cell {
    style: String,
    text: String,
    wide: usize,
}

impl Cell {
    /// Terminals agree on how wide it is.
    fn plain(&self) -> bool {
        let mut c = self.text.chars();
        // Latin, and the lines, blocks, marks and spinner the panel is made of.
        let known = |c| matches!(c, ' '..='\u{24f}' | '\u{2010}'..='\u{2027}' | '\u{203a}' | '\u{2500}'..='\u{259f}' | '\u{2800}'..='\u{28ff}');
        self.wide == 1 && c.next().is_some_and(known) && c.next().is_none()
    }
}

fn cells(l: &str) -> Vec<Cell> {
    let mut out: Vec<Cell> = vec![];
    let mut style = String::new();
    let mut chars = l.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            let code: String = chars.by_ref().take_while(|c| *c != 'm').collect();
            if code == "[0" || code == "[" {
                style.clear();
            } else {
                let _ = write!(style, "\x1b{code}m");
            }
            continue;
        }
        match (c.width().unwrap_or(0), out.last_mut()) {
            (0, Some(last)) => last.text.push(c),
            (wide, _) => out.push(Cell {
                style: style.clone(),
                text: c.into(),
                wide,
            }),
        }
    }
    out
}

/// The part of `new` that differs from `old`, if it can be written alone: its column and
/// its bytes. `None`: the line has to be written whole.
fn change(old: &str, new: &str) -> Option<(usize, String)> {
    let (a, b) = (cells(old), cells(new));
    if a.len() != b.len() {
        return None;
    }
    let first = a.iter().zip(&b).position(|(x, y)| x != y)?;
    let last = a.iter().zip(&b).rposition(|(x, y)| x != y)?;
    // A character terminals disagree on would put the rest in the wrong column.
    if !(a[..=last].iter().chain(&b[..=last])).all(Cell::plain) {
        return None;
    }
    let (mut out, mut style) = (String::new(), "");
    for c in &b[first..=last] {
        if c.style != style {
            if !style.is_empty() {
                out.push_str("\x1b[0m");
            }
            out.push_str(&c.style);
            style = &c.style;
        }
        out.push_str(&c.text);
    }
    if !style.is_empty() {
        out.push_str("\x1b[0m");
    }
    Some((first, out))
}

#[derive(Default)]
pub struct Renderer {
    /// The panel on the screen, and where the cursor is in it.
    lines: Vec<String>,
    row: usize,
    col: usize,
    size: (usize, usize),
    /// The screen can't be trusted: draw everything again.
    stale: bool,
}

/// The bytes of a frame and where they leave the cursor, in rows from the panel's old top.
struct Pen {
    out: String,
    at: usize,
    /// Rows that exist from the old top down; one more needs a new line.
    have: usize,
}

impl Pen {
    fn go(&mut self, row: usize) {
        let to = row.min(self.have - 1);
        match to.cmp(&self.at) {
            std::cmp::Ordering::Less => {
                let _ = write!(self.out, "\x1b[{}A", self.at - to);
            }
            std::cmp::Ordering::Greater => {
                let _ = write!(self.out, "\x1b[{}B", to - self.at);
            }
            std::cmp::Ordering::Equal => {}
        }
        for _ in to..row {
            self.out.push_str("\r\n");
            self.have += 1;
        }
        self.at = row;
    }

    /// Over what is in the row, and only then what was longer than it goes.
    fn whole(&mut self, row: usize, l: &str, cols: usize) {
        self.go(row);
        let _ = write!(self.out, "\r{l}");
        let (rows, end) = lay(l, cols);
        // At the right edge the cursor still is on the last character.
        if end < cols {
            self.out.push_str("\x1b[K");
        }
        self.at += rows - 1;
        self.have = self.have.max(self.at + 1);
    }
}

impl Renderer {
    /// Draw everything again at the next frame.
    pub fn distrust(&mut self) {
        self.stale = true;
    }

    /// The bytes for `lines`, each narrower than the terminal, with the cursor at `row`
    /// and `col`, and `above` on its way to the scrollback over them. Empty: nothing
    /// changed. To be written in one go.
    pub fn frame(
        &mut self,
        above: &str,
        lines: Vec<String>,
        (row, col): (usize, usize),
        size: (usize, usize),
    ) -> Vec<u8> {
        let cols = size.0.max(1);
        let mut pen = Pen {
            out: String::new(),
            at: self.row,
            have: self.lines.len().max(1),
        };
        let redo = self.stale || (size != self.size && !self.lines.is_empty());
        if redo {
            // A narrower terminal wrapped what was there.
            let up: usize = self.lines[..self.row.min(self.lines.len())]
                .iter()
                .map(|l| lay(l, cols).0)
                .sum::<usize>()
                + self.col / cols;
            if up > 0 {
                let _ = write!(pen.out, "\x1b[{up}A");
            }
            pen.out.push_str("\r\x1b[J");
            self.lines.clear();
            (pen.at, pen.have) = (0, 1);
        }
        let mut y = 0;
        if !above.is_empty() {
            // A tab would jump over what it should cover.
            let text = above.replace('\t', "    ");
            for l in text.strip_suffix('\n').unwrap_or(&text).split('\n') {
                pen.whole(y, l, cols);
                y = pen.at + 1;
            }
        }
        let top = y;
        for l in &lines {
            match self.lines.get(y) {
                Some(old) if old == l => {}
                old => match old.and_then(|old| change(old, l)) {
                    Some((col, part)) => {
                        pen.go(y);
                        let _ = write!(pen.out, "\x1b[{}G{part}", col + 1);
                    }
                    None => pen.whole(y, l, cols),
                },
            }
            y += 1;
        }
        for old in y..self.lines.len() {
            pen.go(old);
            pen.out.push_str("\x1b[2K");
        }
        let moved = (top + row, col) != (self.row, self.col);
        let wrote = !pen.out.is_empty();
        if wrote || moved {
            pen.go(top + row);
            let _ = write!(pen.out, "\x1b[{}G", col + 1);
        }
        (self.lines, self.row, self.col) = (lines, row, col);
        (self.size, self.stale) = (size, false);
        if !wrote {
            return pen.out.into_bytes();
        }
        // Terminals that know synchronized updates show it all at once; the others see
        // lines being replaced, never an empty panel.
        format!("\x1b[?2026h\x1b[?25l{}\x1b[?25h\x1b[?2026l", pen.out).into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (usize, usize) = (40, 12);

    fn n(x: usize) -> std::num::NonZero<u16> {
        std::num::NonZero::new(x as u16).unwrap()
    }

    fn term() -> vt100::Parser {
        vt100::Parser::new(n(SIZE.1), n(SIZE.0), 200)
    }

    fn rows(p: &vt100::Parser) -> Vec<String> {
        let (_, cols) = p.screen().size();
        let all = p.screen().rows(0, cols.get());
        all.map(|r| r.trim_end().to_string()).collect()
    }

    fn panel(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| s.to_string()).collect()
    }

    /// Cut at every byte: a row that had something before and after never is empty.
    fn steady(before: &vt100::Parser, bytes: &[u8]) {
        let mut done = term();
        done.process(before.screen().state_formatted().as_bytes());
        let was = rows(&done);
        done.process(bytes);
        let will = rows(&done);
        for n in 0..bytes.len() {
            let mut p = term();
            p.process(before.screen().state_formatted().as_bytes());
            p.process(&bytes[..n]);
            for (i, now) in rows(&p).iter().enumerate() {
                let kept = !was[i].is_empty() && !will[i].is_empty();
                assert!(!kept || !now.is_empty(), "row {i} empty after byte {n}");
                if was[i] == will[i] && !was[i].is_empty() {
                    assert_eq!(now, &was[i], "row {i} touched at byte {n}");
                }
            }
        }
    }

    fn show(r: &mut Renderer, p: &mut vt100::Parser, above: &str, l: &[&str]) -> usize {
        let b = r.frame(above, panel(l), (l.len() - 1, 1), SIZE);
        p.process(&b);
        b.len()
    }

    #[test]
    fn only_what_changed_is_written_and_nothing_blinks() {
        let (mut r, mut p) = (Renderer::default(), term());
        show(
            &mut r,
            &mut p,
            "hello\n",
            &["\x1b[2m⠋ claude\x1b[0m 1s", "box", "keys"],
        );
        assert_eq!(rows(&p)[..4], ["hello", "⠋ claude 1s", "box", "keys"]);
        let same = r.frame(
            "",
            panel(&["\x1b[2m⠋ claude\x1b[0m 1s", "box", "keys"]),
            (2, 1),
            SIZE,
        );
        assert!(same.is_empty());
        let b = r.frame(
            "",
            panel(&["\x1b[2m⠙ claude\x1b[0m 2s", "box", "keys"]),
            (2, 1),
            SIZE,
        );
        steady(&p, &b);
        p.process(&b);
        assert!(!String::from_utf8_lossy(&b).contains("box"), "{}", b.len());
        assert_eq!(rows(&p)[..4], ["hello", "⠙ claude 2s", "box", "keys"]);
        assert_eq!(p.screen().cursor_position(), (3, 1));
        // The cursor alone.
        let b = r.frame(
            "",
            panel(&["\x1b[2m⠙ claude\x1b[0m 2s", "box", "keys"]),
            (1, 2),
            SIZE,
        );
        p.process(&b);
        assert!(b.len() < 12);
        assert_eq!(p.screen().cursor_position(), (2, 2));
    }

    #[test]
    fn a_key_writes_little_in_a_wide_terminal() {
        let mut r = Renderer::default();
        let row = |t: &str| format!("\x1b[2m│\x1b[0m \x1b[1;36m›\x1b[0m {t:<240} \x1b[2m│\x1b[0m");
        let size = (250, 50);
        r.frame("", vec![row("hell")], (0, 8), size);
        let b = r.frame("", vec![row("hello")], (0, 9), size);
        assert!(b.len() < 60, "{}", b.len());
    }

    #[test]
    fn grows_shrinks_and_prints_above() {
        let (mut r, mut p) = (Renderer::default(), term());
        show(&mut r, &mut p, "", &["a one", "box", "keys"]);
        for (above, l) in [
            ("", &["a one", "a two", "a three", "box", "keys"][..]),
            ("", &["a one", "box", "keys"]),
            ("new line\n", &["a one", "box", "keys"]),
            ("x\n\ny\n", &["box", "keys"]),
        ] {
            let b = r.frame(above, panel(l), (l.len() - 1, 1), SIZE);
            steady(&p, &b);
            p.process(&b);
            assert!(!String::from_utf8_lossy(&b).contains("\x1b[J"));
        }
        assert_eq!(rows(&p)[..7], ["new line", "x", "", "y", "box", "keys", ""]);
    }

    #[test]
    fn scrolls_at_the_bottom_without_losing_lines() {
        let (mut r, mut p) = (Renderer::default(), term());
        for i in 0..30 {
            show(
                &mut r,
                &mut p,
                &format!("line {i}\n"),
                &["status", "box", "keys"],
            );
        }
        let got = rows(&p);
        assert_eq!(got[8..], ["line 29", "status", "box", "keys"]);
        // Wider than the terminal: the terminal wraps it, so that it is copied whole.
        let long = "w".repeat(SIZE.0 * 2);
        show(
            &mut r,
            &mut p,
            &format!("{long}\n{long}é\n"),
            &["status", "box", "keys"],
        );
        let got = rows(&p);
        assert_eq!(got[3], "line 29");
        assert_eq!(got[4], "w".repeat(SIZE.0));
        assert_eq!(got[8..], ["é", "status", "box", "keys"]);
        p.screen_mut().set_scrollback(200);
        assert!(rows(&p)[0].starts_with("line"));
    }

    #[test]
    fn wide_and_combining_characters() {
        let (mut r, mut p) = (Renderer::default(), term());
        show(&mut r, &mut p, "", &["日本 1s", "e\u{301} 🦀 1", "box"]);
        show(&mut r, &mut p, "", &["日本 2s", "e\u{301} 🦀 2", "box"]);
        assert_eq!(rows(&p)[..3], ["日本 2s", "e\u{301} 🦀 2", "box"]);
        show(&mut r, &mut p, "tab\there\n", &["日 x", "", "box"]);
        assert_eq!(rows(&p)[..4], ["tab    here", "日 x", "", "box"]);
        assert_eq!(lay("日日日", 5), (2, 2));
        // A wide character wraps early, and the line ends right at the edge: nothing of it
        // is erased.
        let mut p = vt100::Parser::new(n(4), n(4), 0);
        p.process(&Renderer::default().frame("abc界ab\n", vec![], (0, 0), (4, 4)));
        assert_eq!(rows(&p)[..3], ["abc", "界ab", ""]);
    }

    #[test]
    fn a_resize_draws_everything_again() {
        let (mut r, mut p) = (Renderer::default(), term());
        show(&mut r, &mut p, "above\n", &["status", "box", "keys"]);
        // The emulator, like many terminals, doesn't wrap again: what fits stays in place.
        p.screen_mut().set_size(n(12), n(30));
        let b = r.frame("", panel(&["status", "box", "keys"]), (1, 0), (30, 12));
        assert!(String::from_utf8_lossy(&b).contains("\x1b[J"));
        p.process(&b);
        assert_eq!(rows(&p)[..5], ["above", "status", "box", "keys", ""]);
        r.distrust();
        let b = r.frame("", panel(&["status", "box", "keys"]), (1, 0), (30, 12));
        p.process(&b);
        assert_eq!(rows(&p)[..5], ["above", "status", "box", "keys", ""]);
        // Closing: the panel goes, what was said stays.
        p.process(&r.frame("bye\n", vec![], (0, 0), (30, 12)));
        assert_eq!(rows(&p)[..3], ["above", "bye", ""]);
        assert_eq!(p.screen().cursor_position(), (2, 0));
    }
}
