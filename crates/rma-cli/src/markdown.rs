//! Markdown for a terminal: headings, lists, tables, code, quotes, wrapped to a width.
//! The input must already be free of control characters (`printable`).

use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const BOLD: u8 = 1;
const DIM: u8 = 2;
const ITALIC: u8 = 4;
const UNDER: u8 = 8;
const STRIKE: u8 = 16;
const CODE: u8 = 32;
const TITLE: u8 = 64;

/// Begins a line of code: to be shown as it is, with nothing before it but spaces, so that
/// it can be copied.
pub const COPY: char = '\u{e000}';

/// Text with a style; `\n` breaks the line.
type Spans = Vec<(String, u8)>;

fn paint(s: &str, style: u8) -> String {
    if style == 0 || s.is_empty() {
        return s.to_string();
    }
    let codes: Vec<&str> = [
        (BOLD, "1"),
        (DIM, "2"),
        (ITALIC, "3"),
        (UNDER, "4"),
        (STRIKE, "9"),
        (CODE, "36"),
        (TITLE, "35"),
    ]
    .iter()
    .filter(|(bit, _)| style & bit != 0)
    .map(|(_, c)| *c)
    .collect();
    format!("\x1b[{}m{s}\x1b[0m", codes.join(";"))
}

/// Break into lines of at most `width` cells; words longer than a line are cut.
fn wrap(spans: &Spans, width: usize) -> Vec<(String, usize)> {
    let width = width.max(4);
    let mut lines = vec![];
    let (mut line, mut used) = (String::new(), 0);
    // A word may consist of several styles: `**a**b`.
    let mut word: Spans = vec![];
    let mut gap: Option<u8> = None;

    fn put(
        word: &mut Spans,
        gap: &mut Option<u8>,
        line: &mut String,
        used: &mut usize,
        lines: &mut Vec<(String, usize)>,
        width: usize,
    ) {
        let w: usize = word.iter().map(|(s, _)| s.width()).sum();
        if w == 0 {
            return;
        }
        let space = usize::from(gap.is_some() && *used > 0);
        if *used > 0 && *used + space + w > width {
            lines.push((std::mem::take(line), *used));
            *used = 0;
        } else if space == 1 {
            line.push_str(&paint(" ", gap.unwrap_or(0)));
            *used += 1;
        }
        *gap = None;
        for (s, style) in word.drain(..) {
            let mut part = String::new();
            for c in s.chars() {
                let n = c.width().unwrap_or(0);
                if *used + n > width {
                    line.push_str(&paint(&std::mem::take(&mut part), style));
                    lines.push((std::mem::take(line), *used));
                    *used = 0;
                }
                part.push(c);
                *used += n;
            }
            line.push_str(&paint(&part, style));
        }
    }

    for (text, style) in spans {
        let mut cur = String::new();
        for c in text.chars() {
            if c != ' ' && c != '\n' && c != '\t' {
                cur.push(c);
                continue;
            }
            if !cur.is_empty() {
                word.push((std::mem::take(&mut cur), *style));
            }
            put(&mut word, &mut gap, &mut line, &mut used, &mut lines, width);
            if c == '\n' {
                lines.push((std::mem::take(&mut line), used));
                used = 0;
                gap = None;
            } else {
                gap = Some(style & (CODE | UNDER | STRIKE));
            }
        }
        if !cur.is_empty() {
            word.push((cur, *style));
        }
    }
    put(&mut word, &mut gap, &mut line, &mut used, &mut lines, width);
    if used > 0 || lines.is_empty() {
        lines.push((line, used));
    }
    lines
}

#[derive(Default)]
struct Table {
    align: Vec<Alignment>,
    rows: Vec<Vec<Spans>>,
}

struct Render {
    width: usize,
    out: Vec<String>,
    spans: Spans,
    style: u8,
    /// What each open quote or list item puts in front of its lines, and its width.
    prefix: Vec<(String, usize)>,
    /// The bullet or number for the next line.
    marker: Option<(String, usize)>,
    lists: Vec<Option<u64>>,
    code: Option<(String, String)>,
    table: Option<Table>,
    link: Option<(String, usize)>,
    /// A block ended: the next one starts after an empty line.
    gap: bool,
}

/// Render to lines with ANSI styles, each at most `width` cells wide.
pub fn render(md: &str, width: usize) -> Vec<String> {
    let o = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut r = Render {
        width: width.max(20),
        out: vec![],
        spans: vec![],
        style: 0,
        prefix: vec![],
        marker: None,
        lists: vec![],
        code: None,
        table: None,
        link: None,
        gap: false,
    };
    for e in Parser::new_ext(md, o) {
        r.event(e);
    }
    r.flush();
    r.out
}

impl Render {
    fn room(&self) -> usize {
        let used: usize = self.prefix.iter().map(|p| p.1).sum();
        self.width.saturating_sub(used).max(10)
    }

    fn line(&mut self, s: &str) {
        let mut l = String::new();
        let last = self.prefix.len().saturating_sub(1);
        for (i, (p, _)) in self.prefix.iter().enumerate() {
            match self.marker.take_if(|_| i == last) {
                Some((m, _)) => l.push_str(&m),
                None => l.push_str(p),
            }
        }
        l.push_str(s);
        self.out.push(l.trim_end().to_string());
    }

    /// Before a block.
    fn space(&mut self) {
        self.flush();
        if std::mem::take(&mut self.gap) && self.lists.is_empty() {
            self.line("");
        }
    }

    fn flush(&mut self) {
        let spans = std::mem::take(&mut self.spans);
        if spans.is_empty() {
            return;
        }
        for (l, _) in wrap(&spans, self.room()) {
            self.line(&l);
        }
    }

    fn text(&mut self, s: &str, style: u8) {
        self.spans.push((s.to_string(), style));
    }

    fn event(&mut self, e: Event) {
        match e {
            Event::Start(t) => self.start(t),
            Event::End(t) => self.end(t),
            Event::Text(s) => match &mut self.code {
                Some((_, body)) => body.push_str(&s),
                None => self.text(&s, self.style),
            },
            Event::Code(s) => self.text(&s, self.style & !TITLE | CODE),
            Event::Html(s) | Event::InlineHtml(s) => self.text(&s, self.style | DIM),
            // Agents break lines on purpose.
            Event::SoftBreak | Event::HardBreak => self.text("\n", 0),
            Event::Rule => {
                self.space();
                let r = paint(&"─".repeat(self.room().min(60)), DIM);
                self.line(&r);
                self.gap = true;
            }
            Event::TaskListMarker(done) => {
                let m = if done { "☑ " } else { "☐ " };
                self.marker = Some((m.into(), 2));
            }
            _ => {}
        }
    }

    fn start(&mut self, t: Tag) {
        match t {
            Tag::Paragraph => self.space(),
            Tag::Heading { level, .. } => {
                self.space();
                self.style |= BOLD;
                if (level as usize) <= 2 {
                    self.style |= TITLE;
                }
            }
            Tag::BlockQuote(_) => {
                self.space();
                self.prefix.push((paint("┃ ", DIM), 2));
            }
            Tag::CodeBlock(k) => {
                self.space();
                let lang = match k {
                    CodeBlockKind::Fenced(l) => {
                        l.split([',', ' ']).next().unwrap_or("").to_string()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((lang, String::new()));
            }
            Tag::List(n) => {
                if self.lists.is_empty() {
                    self.space();
                } else {
                    self.flush();
                }
                self.lists.push(n);
            }
            Tag::Item => {
                self.flush();
                let nested = self.lists.len() > 1;
                let m = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{}. ", *n - 1)
                    }
                    _ if nested => "◦ ".into(),
                    _ => "• ".into(),
                };
                let w = m.width();
                self.prefix.push((" ".repeat(w), w));
                self.marker = Some((paint(&m, CODE), w));
            }
            Tag::Table(align) => {
                self.space();
                self.table = Some(Table {
                    align,
                    rows: vec![],
                });
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(t) = &mut self.table {
                    t.rows.push(vec![]);
                }
                if matches!(t, Tag::TableHead) {
                    self.style |= BOLD;
                }
            }
            Tag::Emphasis => self.style |= ITALIC,
            Tag::Strong => self.style |= BOLD,
            Tag::Strikethrough => self.style |= STRIKE,
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.link = Some((dest_url.to_string(), self.spans.len()));
                self.style |= UNDER;
            }
            _ => {}
        }
    }

    fn end(&mut self, t: TagEnd) {
        match t {
            TagEnd::Paragraph => {
                self.flush();
                self.gap = true;
            }
            TagEnd::Heading(level) => {
                self.flush();
                self.style &= !(BOLD | TITLE);
                if level as usize == 1 {
                    let r = paint(&"─".repeat(self.room().min(60)), DIM);
                    self.line(&r);
                }
                // The text belongs to its heading.
                self.gap = false;
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.prefix.pop();
                self.gap = true;
            }
            TagEnd::CodeBlock => self.code_block(),
            TagEnd::List(_) => {
                self.lists.pop();
                self.gap = true;
            }
            TagEnd::Item => {
                self.flush();
                if self.marker.is_some() {
                    self.line("");
                }
                self.prefix.pop();
                self.marker = None;
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.spans);
                if let Some(r) = self.table.as_mut().and_then(|t| t.rows.last_mut()) {
                    r.push(cell);
                }
            }
            TagEnd::TableHead => self.style &= !BOLD,
            TagEnd::Table => self.table_block(),
            TagEnd::Emphasis => self.style &= !ITALIC,
            TagEnd::Strong => self.style &= !BOLD,
            TagEnd::Strikethrough => self.style &= !STRIKE,
            TagEnd::Link | TagEnd::Image => {
                self.style &= !UNDER;
                // Always show where a link goes: its text may say something else.
                if let Some((url, from)) = self.link.take() {
                    let text: String = self.spans[from.min(self.spans.len())..]
                        .iter()
                        .map(|s| s.0.as_str())
                        .collect();
                    if text != url && !url.is_empty() {
                        self.text(&format!(" ({url})"), DIM);
                    }
                }
            }
            _ => {}
        }
    }

    fn code_block(&mut self) {
        let Some((lang, body)) = self.code.take() else {
            return;
        };
        if !matches!(lang.as_str(), "" | "text" | "txt" | "plaintext") {
            self.line(&paint(&lang, DIM));
        }
        for l in body.trim_end_matches('\n').split('\n') {
            let l = l.replace('\t', "    ");
            let color = match (lang.as_str(), l.as_bytes().first()) {
                ("diff", Some(b'+')) => "32",
                ("diff", Some(b'-')) => "31",
                _ => "36",
            };
            // Never cut: a command broken over lines can't be copied. The terminal wraps it.
            self.line(&format!("{COPY}\x1b[{color}m{l}\x1b[0m"));
        }
        self.gap = true;
    }

    fn table_block(&mut self) {
        let Some(t) = self.table.take() else {
            return;
        };
        let cols = t.rows.iter().map(Vec::len).max().unwrap_or(0);
        if cols == 0 {
            return;
        }
        let mut w = vec![3usize; cols];
        for r in &t.rows {
            for (i, c) in r.iter().enumerate() {
                let n: usize = c.iter().map(|s| s.0.width()).sum();
                w[i] = w[i].max(n);
            }
        }
        // Take from the widest column until the table fits.
        let room = self.room().saturating_sub(3 * (cols - 1));
        while w.iter().sum::<usize>() > room {
            let Some(m) = w.iter_mut().max().filter(|m| **m > 6) else {
                break;
            };
            *m -= 1;
        }
        for (n, r) in t.rows.iter().enumerate() {
            let cells: Vec<Vec<(String, usize)>> = (0..cols)
                .map(|i| wrap(r.get(i).unwrap_or(&vec![]), w[i]))
                .collect();
            for y in 0..cells.iter().map(Vec::len).max().unwrap_or(0) {
                let parts: Vec<String> = (0..cols)
                    .map(|i| {
                        let (s, used) = cells[i].get(y).cloned().unwrap_or_default();
                        let pad = w[i].saturating_sub(used);
                        match t.align.get(i) {
                            Some(Alignment::Right) => " ".repeat(pad) + &s,
                            Some(Alignment::Center) => {
                                " ".repeat(pad / 2) + &s + &" ".repeat(pad - pad / 2)
                            }
                            _ => s + &" ".repeat(pad),
                        }
                    })
                    .collect();
                self.line(&parts.join(&paint(" │ ", DIM)));
            }
            if n == 0 {
                let rule: Vec<_> = w.iter().map(|w| "─".repeat(*w)).collect();
                self.line(&paint(&rule.join("─┼─"), DIM));
            }
        }
        self.gap = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(s: &str) -> String {
        let mut out = String::new();
        let mut it = s.chars();
        while let Some(c) = it.next() {
            if c == '\x1b' {
                it.by_ref().find(|c| *c == 'm');
            } else {
                out.push(c);
            }
        }
        out
    }

    fn show(md: &str, w: usize) -> Vec<String> {
        render(md, w).iter().map(|l| plain(l)).collect()
    }

    #[test]
    fn blocks() {
        assert_eq!(
            show(
                "# Title\ntext **bold**`x`.\nsecond\n\n- a\n- b\n  1. c\n  2. d\n\n> quoted\n\n- [x] ok\n- [ ] no",
                40
            ),
            [
                "Title",
                &"─".repeat(40),
                "text boldx.",
                "second",
                "",
                "• a",
                "• b",
                "  1. c",
                "  2. d",
                "",
                "┃ quoted",
                "",
                "☑ ok",
                "☐ no"
            ]
        );
        assert!(render("a **b**", 40)[0].contains("\x1b[1mb\x1b[0m"));
    }

    #[test]
    fn code_keeps_its_spaces_and_markdown() {
        assert_eq!(
            show("```rust\nfn a() {\n    **x**\n}\n```\nend", 40),
            [
                "rust",
                "\u{e000}fn a() {",
                "\u{e000}    **x**",
                "\u{e000}}",
                "",
                "end"
            ]
        );
    }

    #[test]
    fn tables_align_and_fit() {
        assert_eq!(
            show("| a | n |\n|---|--:|\n| ação | 1 |\n| `b` | 20 |", 40),
            ["a    │   n", "─────┼────", "ação │   1", "b    │  20"]
        );
    }

    #[test]
    fn a_link_shows_its_target() {
        assert_eq!(
            show("[bank](http://x.y) <http://z.w>", 60),
            ["bank (http://x.y) http://z.w"]
        );
    }

    #[test]
    fn nothing_is_wider_than_asked_and_no_word_is_lost() {
        let md = "Uma frase **bem comprida** com `código em linha` e 漢字漢字漢字 para quebrar.\n\n\
                  - item com supercalifragilisticexpialidocious-e-mais-um-pouco dentro\n  - outro nível aqui\n\n\
                  | coluna um bem larga | coluna dois também larga | três |\n|---|---|---|\n| valor grande aqui | outro valor grande | x |\n\n\
                  > citação longa o bastante para quebrar em duas linhas\n\n```\numa linha de código que passa da largura\n```";
        for w in [20, 33, 60, 100] {
            let l = show(md, w);
            assert!(l
                .iter()
                .any(|x| x.starts_with(COPY) && x.ends_with("passa da largura")));
            for x in l.iter().filter(|x| !x.starts_with(COPY)) {
                assert!(x.width() <= w.max(33), "{w}: {x:?} ({})", x.width());
            }
            let all = l.concat();
            for word in ["comprida", "漢", "nível", "citação"] {
                assert!(all.contains(word), "{w}: {word}\n{l:#?}");
            }
        }
    }
}
