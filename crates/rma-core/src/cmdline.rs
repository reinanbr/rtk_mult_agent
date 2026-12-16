//! Conservative reading of a shell command line.
//!
//! This is not a shell parser. It recognizes a small, safe subset: words with quotes,
//! the separators `| || && ;`, redirections, heredocs (`<<EOF`, `<<-EOF`) and here-strings
//! (`<<<word`), and `$(…)` whose inner line is itself read-only. Anything else (other
//! command substitutions, backquotes, `$(…)` in an unquoted heredoc body, subshells,
//! groups, background `&`, unbalanced quotes) makes the line [`Parsed::unsupported`], and
//! callers treat that as "may write, don't cache".

/// A redirection such as `2>/dev/null` or `2>&1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redirect {
    pub op: String,
    pub target: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Segment {
    /// Leading `NAME=value` assignments.
    pub env: Vec<String>,
    /// Words after quote removal (globs and `$VAR` are left as written).
    pub words: Vec<String>,
    pub redirects: Vec<Redirect>,
    /// A word contained an unquoted `$` (variable expansion).
    pub has_expansion: bool,
    /// Byte offset in the line where the segment begins (its first word, assignment or
    /// redirection). Lets callers insert text before a segment without re-quoting.
    pub start: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parsed {
    pub segments: Vec<Segment>,
    /// Separators between segments (`|`, `||`, `&&`, `;`).
    pub separators: Vec<String>,
    /// Why the line is outside the supported subset (None = supported).
    pub unsupported: Option<&'static str>,
}

impl Parsed {
    /// One plain command, no env prefix, no redirections, no separators.
    pub fn single_simple(&self) -> Option<&Segment> {
        match (&self.unsupported, self.segments.as_slice()) {
            (None, [seg]) if seg.env.is_empty() && seg.redirects.is_empty() => Some(seg),
            _ => None,
        }
    }
}

pub fn parse(line: &str) -> Parsed {
    let mut p = Parsed::default();
    let mut seg = Segment::default();
    let chars: Vec<char> = line.chars().collect();
    // Byte offset of each char (and of the end), for `Segment::start`.
    let byte_at: Vec<usize> = line
        .char_indices()
        .map(|(b, _)| b)
        .chain(std::iter::once(line.len()))
        .collect();
    let mut i = 0;
    let n = chars.len();
    let mark = |seg: &mut Segment, i: usize| {
        if seg.words.is_empty() && seg.env.is_empty() && seg.redirects.is_empty() {
            seg.start = byte_at[i];
        }
    };

    macro_rules! bail {
        ($why:expr) => {{
            p.unsupported = Some($why);
            return p;
        }};
    }

    let push_seg = |p: &mut Parsed, seg: &mut Segment| {
        p.segments.push(std::mem::take(seg));
    };
    // Heredocs opened on the current line; their bodies start after its newline.
    let mut pending: Vec<Heredoc> = Vec::new();

    while i < n {
        let c = chars[i];
        match c {
            ' ' | '\t' => {
                i += 1;
            }
            '\n' | ';' => {
                if !(seg.words.is_empty() && seg.env.is_empty()) {
                    push_seg(&mut p, &mut seg);
                    p.separators.push(";".into());
                }
                i += 1;
                if c == '\n' && !pending.is_empty() {
                    match skip_heredoc_bodies(&chars, i, pending.drain(..)) {
                        Ok(next) => i = next,
                        Err(why) => bail!(why),
                    }
                }
            }
            '|' | '&' => {
                let two = i + 1 < n && chars[i + 1] == c;
                if c == '&' && !two {
                    // `&>file` redirect or background `&`.
                    if i + 1 < n && chars[i + 1] == '>' {
                        mark(&mut seg, i);
                        let (op, next) = read_redirect_op(&chars, i);
                        i = next;
                        let (target, next) = match read_word(&chars, i) {
                            Ok(Some(w)) => w,
                            _ => bail!("redirect without target"),
                        };
                        i = next;
                        seg.redirects.push(Redirect {
                            op,
                            target: target.0,
                        });
                        continue;
                    }
                    bail!("background &");
                }
                if c == '|' && i + 1 < n && chars[i + 1] == '&' {
                    bail!("|& pipe");
                }
                // `S=/x && cmd` is fine (it sets a shell variable); `&& cmd` is not.
                if seg.words.is_empty() && seg.env.is_empty() {
                    bail!("empty command before separator");
                }
                push_seg(&mut p, &mut seg);
                p.separators
                    .push(if two { format!("{c}{c}") } else { "|".into() });
                i += if two { 2 } else { 1 };
            }
            '>' | '<' => {
                if c == '<' && i + 1 < n && chars[i + 1] == '<' {
                    // `<<EOF`, `<<-EOF` (strips leading tabs) or the here-string `<<<word`.
                    mark(&mut seg, i);
                    let op = match chars.get(i + 2) {
                        Some('<') => "<<<",
                        Some('-') => "<<-",
                        _ => "<<",
                    };
                    let mut j = i + op.len();
                    while j < n && matches!(chars[j], ' ' | '\t') {
                        j += 1;
                    }
                    let ((word, expansion, quoted), next) = match read_word(&chars, j) {
                        Ok(Some(w)) => w,
                        Ok(None) => bail!("redirect without target"),
                        Err(why) => bail!(why),
                    };
                    i = next;
                    if op == "<<<" {
                        seg.has_expansion |= expansion;
                    } else {
                        pending.push(Heredoc {
                            delimiter: word.clone(),
                            strip_tabs: op == "<<-",
                            literal: quoted,
                        });
                    }
                    seg.redirects.push(Redirect {
                        op: op.into(),
                        target: word,
                    });
                    continue;
                }
                if c == '<' && i + 1 < n && chars[i + 1] == '(' {
                    bail!("process substitution");
                }
                mark(&mut seg, i);
                let (op, next) = read_redirect_op(&chars, i);
                i = next;
                let (target, next) = match read_word(&chars, i) {
                    Ok(Some(w)) => w,
                    _ => bail!("redirect without target"),
                };
                i = next;
                seg.redirects.push(Redirect {
                    op,
                    target: target.0,
                });
            }
            '(' | ')' => bail!("subshell"),
            '`' => bail!("command substitution"),
            '#' if seg.words.is_empty()
                || matches!(chars.get(i.wrapping_sub(1)), Some(' ' | '\t')) =>
            {
                // Comment to end of line.
                while i < n && chars[i] != '\n' {
                    i += 1;
                }
            }
            _ => {
                mark(&mut seg, i);
                // An fd-prefixed redirect like `2>`, `2>>`, `2>&1`.
                if c.is_ascii_digit() {
                    let mut j = i;
                    while j < n && chars[j].is_ascii_digit() {
                        j += 1;
                    }
                    if j < n && (chars[j] == '>' || chars[j] == '<') {
                        let fd: String = chars[i..j].iter().collect();
                        let (op, next) = read_redirect_op(&chars, j);
                        if op.starts_with("<<") {
                            bail!("heredoc on a file descriptor");
                        }
                        let (target, next) = match read_word(&chars, next) {
                            Ok(Some(w)) => w,
                            _ => bail!("redirect without target"),
                        };
                        i = next;
                        seg.redirects.push(Redirect {
                            op: format!("{fd}{op}"),
                            target: target.0,
                        });
                        continue;
                    }
                }
                let ((word, expansion, quoted_any), next) = match read_word(&chars, i) {
                    Ok(Some(w)) => w,
                    Ok(None) => {
                        i += 1;
                        continue;
                    }
                    Err(why) => bail!(why),
                };
                i = next;
                seg.has_expansion |= expansion;
                let is_assignment = !quoted_any
                    && seg.words.is_empty()
                    && word.split_once('=').is_some_and(|(k, _)| is_name(k));
                if is_assignment {
                    seg.env.push(word);
                } else if seg.words.is_empty() && (word == "{" || word == "}") {
                    bail!("command group");
                } else {
                    seg.words.push(word);
                }
            }
        }
    }
    if !pending.is_empty() {
        bail!("unterminated heredoc");
    }
    if !seg.words.is_empty() || !seg.env.is_empty() || !seg.redirects.is_empty() {
        p.segments.push(seg);
    } else if !p.separators.is_empty() && p.separators.last().map(String::as_str) != Some(";") {
        p.unsupported = Some("trailing operator");
    }
    // A trailing `;` leaves a separator with nothing after it: drop it.
    if p.separators.len() >= p.segments.len() && !p.separators.is_empty() {
        p.separators.pop();
    }
    if p.segments.is_empty() {
        p.unsupported = Some("empty command");
    }
    p
}

struct Heredoc {
    delimiter: String,
    strip_tabs: bool,
    /// The delimiter was quoted: the body is taken as is, with no expansion.
    literal: bool,
}

/// Skip the bodies of the heredocs opened on the line that ended just before `i`, in
/// order. Returns where the next line starts. A body that would run a command
/// (`$(…)` or a backquote, unless the delimiter was quoted) is refused, and so is a
/// missing delimiter line.
fn skip_heredoc_bodies(
    chars: &[char],
    mut i: usize,
    docs: impl Iterator<Item = Heredoc>,
) -> Result<usize, &'static str> {
    let n = chars.len();
    for doc in docs {
        loop {
            if i >= n {
                return Err("unterminated heredoc");
            }
            let end = chars[i..]
                .iter()
                .position(|&c| c == '\n')
                .map_or(n, |k| i + k);
            let line: String = chars[i..end].iter().collect();
            i = (end + 1).min(n);
            let cmp = if doc.strip_tabs {
                line.trim_start_matches('\t')
            } else {
                line.as_str()
            };
            if cmp == doc.delimiter {
                break;
            }
            if !doc.literal && (line.contains("$(") || line.contains('`')) {
                return Err("command substitution");
            }
        }
    }
    Ok(i)
}

fn is_name(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn read_redirect_op(chars: &[char], mut i: usize) -> (String, usize) {
    let mut op = String::new();
    while i < chars.len() && matches!(chars[i], '>' | '<' | '&' | '|') && op.len() < 3 {
        op.push(chars[i]);
        i += 1;
    }
    while i < chars.len() && matches!(chars[i], ' ' | '\t') {
        i += 1;
    }
    (op, i)
}

type Word = (String, bool, bool);

/// Read one word starting at `i`. Returns (word, had unquoted `$`, had quotes).
fn read_word(chars: &[char], mut i: usize) -> Result<Option<(Word, usize)>, &'static str> {
    let n = chars.len();
    let mut w = String::new();
    let mut expansion = false;
    let mut quoted = false;
    let start = i;
    while i < n {
        let c = chars[i];
        match c {
            ' ' | '\t' | '\n' | ';' | '|' | '&' | '>' | '<' | '(' | ')' => break,
            '`' => return Err("command substitution"),
            '\\' => {
                if i + 1 < n {
                    w.push(chars[i + 1]);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            '\'' => {
                quoted = true;
                i += 1;
                while i < n && chars[i] != '\'' {
                    w.push(chars[i]);
                    i += 1;
                }
                if i >= n {
                    return Err("unbalanced quote");
                }
                i += 1;
            }
            '"' => {
                quoted = true;
                i += 1;
                while i < n && chars[i] != '"' {
                    match chars[i] {
                        '`' => return Err("command substitution"),
                        '$' if i + 1 < n && chars[i + 1] == '(' => {
                            let next = read_only_substitution(chars, i)?;
                            w.extend(&chars[i..next]);
                            expansion = true;
                            i = next;
                        }
                        '$' => {
                            expansion = true;
                            w.push('$');
                            i += 1;
                        }
                        '\\' if i + 1 < n && matches!(chars[i + 1], '"' | '\\' | '$' | '`') => {
                            w.push(chars[i + 1]);
                            i += 2;
                        }
                        ch => {
                            w.push(ch);
                            i += 1;
                        }
                    }
                }
                if i >= n {
                    return Err("unbalanced quote");
                }
                i += 1;
            }
            '$' => {
                if i + 1 < n && chars[i + 1] == '(' {
                    let next = read_only_substitution(chars, i)?;
                    w.extend(&chars[i..next]);
                    expansion = true;
                    i = next;
                    continue;
                }
                expansion = true;
                w.push('$');
                i += 1;
            }
            ch => {
                w.push(ch);
                i += 1;
            }
        }
    }
    if i == start {
        return Ok(None);
    }
    Ok(Some(((w, expansion, quoted), i)))
}

/// `$(…)` starting at `i` (on the `$`): the index just past its `)`, when the inner line
/// parses and is read-only. Its output only becomes arguments, so the line around it can
/// still be judged on its own. `$((…))` (arithmetic) and anything unbalanced are refused.
fn read_only_substitution(chars: &[char], i: usize) -> Result<usize, &'static str> {
    const WHY: &str = "command substitution";
    let n = chars.len();
    if chars.get(i + 2) == Some(&'(') {
        return Err(WHY);
    }
    let mut j = i + 2;
    let mut depth = 1;
    while j < n {
        match chars[j] {
            '\\' => j += 1,
            '\'' => {
                j += 1;
                while j < n && chars[j] != '\'' {
                    j += 1;
                }
            }
            '"' => {
                j += 1;
                while j < n && chars[j] != '"' {
                    if chars[j] == '\\' {
                        j += 1;
                    }
                    j += 1;
                }
            }
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        j += 1;
    }
    if j >= n {
        return Err(WHY);
    }
    let inner: String = chars[i + 2..j].iter().collect();
    if is_read_only(&parse(&inner)) {
        Ok(j + 1)
    } else {
        Err(WHY)
    }
}

/// The command a segment really runs: env prefix dropped, a leading `rtk` dropped.
/// `rtk git status` → `["git", "status"]`; `rtk read f` → `["read", "f"]`.
pub fn logical_argv(seg: &Segment) -> &[String] {
    let w = seg.words.as_slice();
    match w.first().map(String::as_str) {
        Some(first) if basename(first) == "rtk" => &w[1..],
        _ => w,
    }
}

pub fn basename(s: &str) -> &str {
    s.rsplit('/').next().unwrap_or(s)
}

/// Redirections that cannot write files.
fn harmless_redirect(r: &Redirect) -> bool {
    let to_null = r.target == "/dev/null";
    let dup = r.op.ends_with(">&") && r.target.chars().all(|c| c.is_ascii_digit());
    let stdin_from_null = r.op.ends_with('<') && r.target == "/dev/null";
    to_null || dup || stdin_from_null || inline_stdin(r)
}

/// A heredoc or here-string: stdin comes from the command line itself.
fn inline_stdin(r: &Redirect) -> bool {
    matches!(r.op.as_str(), "<<" | "<<-" | "<<<")
}

/// `NAME=value` alone: sets a shell variable and runs nothing.
fn assignment_only(seg: &Segment) -> bool {
    seg.words.is_empty() && seg.redirects.is_empty()
}

/// True when every part of the line is known not to modify files. Anything we can't
/// prove read-only returns false; the caller then treats the command as a writer.
pub fn is_read_only(p: &Parsed) -> bool {
    if p.unsupported.is_some() {
        return false;
    }
    p.segments.iter().all(|seg| {
        assignment_only(seg)
            || seg.redirects.iter().all(harmless_redirect) && read_only_argv(logical_argv(seg))
    })
}

/// Like [`is_read_only`], for a line the hook produced: a segment
/// `rma exec [options] -- <command…>` is judged by `<command…>`. Without this, every
/// wrapped chain (`rma exec … -- git status && rma exec … -- rg x`) looked like a writer
/// when it finished, and its end bumped the repo epoch, discarding the cache.
pub fn is_read_only_unwrapped(p: &Parsed) -> bool {
    if p.unsupported.is_some() {
        return false;
    }
    p.segments.iter().all(|seg| {
        let argv = logical_argv(seg);
        assignment_only(seg)
            || seg.redirects.iter().all(harmless_redirect)
                && read_only_argv(exec_inner(argv).unwrap_or(argv))
    })
}

/// `<command…>` of `rma exec [options] -- <command…>`.
pub fn exec_inner(argv: &[String]) -> Option<&[String]> {
    let prog = basename(argv.first()?);
    let prog = prog.strip_suffix(".exe").unwrap_or(prog);
    if !matches!(prog, "rma" | "rtk_mult_agent") || argv.get(1).map(String::as_str) != Some("exec")
    {
        return None;
    }
    let i = argv.iter().position(|a| a == "--")?;
    let inner = &argv[i + 1..];
    Some(match inner.first() {
        Some(first) if basename(first) == "rtk" => &inner[1..],
        _ => inner,
    })
}

fn has_flag(args: &[String], flags: &[&str]) -> bool {
    args.iter().any(|a| {
        flags
            .iter()
            .any(|f| a == f || (f.starts_with("--") && a.starts_with(&format!("{f}="))))
    })
}

fn positional(args: &[String]) -> Vec<&String> {
    args.iter().filter(|a| !a.starts_with('-')).collect()
}

/// `sed -n '<line>p'` / `sed -n '<from>,<to>p' [files]`: the one sed form agents use to
/// read line ranges. Any other script could write (`w`, `e`, `-i`), so it is refused.
pub fn sed_print_only(args: &[String]) -> bool {
    let [n, script, files @ ..] = args else {
        return false;
    };
    let addr = |a: &str| !a.is_empty() && (a == "$" || a.chars().all(|c| c.is_ascii_digit()));
    let range_ok = script
        .strip_suffix('p')
        .is_some_and(|r| match r.split_once(',') {
            Some((a, b)) => addr(a) && addr(b),
            None => addr(r),
        });
    n == "-n" && range_ok && files.iter().all(|f| !f.starts_with('-'))
}

/// Read-only check for one logical command.
pub fn read_only_argv(argv: &[String]) -> bool {
    let Some(cmd) = argv.first() else {
        return false;
    };
    if version_form(argv) || external_read_only(argv) || build_check(argv) {
        return true;
    }
    let args = &argv[1..];
    match basename(cmd) {
        "git" => git_read_only(args),
        "ls" | "wc" | "cat" | "head" | "grep" | "egrep" | "fgrep" | "cut" | "tr" | "nl"
        | "basename" | "dirname" | "realpath" | "readlink" | "pwd" | "echo" | "printf" | "true"
        | "false" | "which" | "type" | "stat" | "file" | "du" | "diff" | "cmp" | "comm" | "jq"
        | "cd" | "read" | "smart" | "json" | "deps" => true,
        "tail" => !has_flag(args, &["-f", "-F", "--follow", "--retry"]),
        // Not cacheable, but they leave the repo alone: run in the background, they must not
        // make it look like something may be writing.
        "sleep" => true,
        "gh" => matches!(args, [run, watch, ..] if run == "run" && watch == "watch"),
        "curl" => curl_no_file_output(args),
        "sed" => sed_print_only(args),
        "tree" => !has_flag(args, &["-o"]),
        "sort" => !has_flag(args, &["-o", "--output"]),
        "uniq" => positional(args).len() <= 1,
        "rg" => !has_flag(args, &["--pre", "--pre-glob"]),
        "find" => !has_flag(
            args,
            &[
                "-exec", "-execdir", "-ok", "-okdir", "-delete", "-fprint", "-fprint0", "-fprintf",
                "-fls",
            ],
        ),
        _ => false,
    }
}

/// `curl` that writes nothing to disk: no output, header, cookie-jar, trace or config file
/// option, in long form or inside a short-flag cluster (`-sSLo f`), and no `%output{}`.
fn curl_no_file_output(args: &[String]) -> bool {
    const LONG: &[&str] = &[
        "--output",
        "--remote-name",
        "--remote-name-all",
        "--remote-header-name",
        "--output-dir",
        "--create-dirs",
        "--dump-header",
        "--cookie-jar",
        "--trace",
        "--trace-ascii",
        "--libcurl",
        "--etag-save",
        "--hsts",
        "--alt-svc",
        "--config",
        "--stderr",
    ];
    !args.iter().any(|a| {
        if a.contains("%output{") {
            return true;
        }
        if let Some(long) = a.strip_prefix("--") {
            let name = long.split('=').next().unwrap_or(long);
            return LONG.contains(&format!("--{name}").as_str());
        }
        a.strip_prefix('-')
            .is_some_and(|short| short.chars().any(|c| "oODcKJ".contains(c)))
    })
}

fn git_read_only(args: &[String]) -> bool {
    let Some(sub) = args.first() else {
        return false;
    };
    let rest = &args[1..];
    if has_flag(rest, &["--output"]) {
        return false;
    }
    match sub.as_str() {
        "status" | "log" | "diff" | "show" | "ls-files" | "ls-tree" | "grep" | "blame"
        | "rev-parse" | "describe" | "shortlog" | "cat-file" | "rev-list" | "merge-base"
        | "name-rev" | "whatchanged" => true,
        "branch" => rest.iter().all(|a| {
            matches!(
                a.as_str(),
                "-a" | "-r"
                    | "-v"
                    | "-vv"
                    | "-l"
                    | "--list"
                    | "--all"
                    | "--remotes"
                    | "--verbose"
                    | "--show-current"
                    | "--no-color"
                    | "--color=never"
            )
        }),
        "remote" => rest.iter().all(|a| a == "-v" || a == "--verbose"),
        "tag" => rest.iter().all(|a| a == "-l" || a == "--list"),
        "stash" => rest.first().map(String::as_str) == Some("list"),
        "config" => has_flag(
            rest,
            &["--get", "--get-all", "--get-regexp", "--list", "-l"],
        ),
        _ => false,
    }
}

/// Tools whose `--version` / `--help` output depends only on the binary, environment and
/// toolchain files. (`-h` is left out: `du -h`, `ls -h`, `sort -h` mean something else.)
const VERSION_TOOLS: &[&str] = &[
    "cargo", "rustc", "rustup", "rtk", "node", "npm", "pnpm", "yarn", "deno", "bun", "tsc", "go",
    "python", "python3", "pip", "pip3", "uv", "java", "javac", "mvn", "gradle", "make", "cmake",
    "gcc", "clang", "docker", "kubectl", "gh", "rg", "git", "jq",
];

/// `<tool> --version`, `<tool> -V`, `<tool> [<sub>] --help`, `go|docker|kubectl version`.
pub fn version_form(argv: &[String]) -> bool {
    let tool = |p: &String| VERSION_TOOLS.contains(&basename(p));
    match argv {
        [p, f] if tool(p) => {
            f == "--version"
                || f == "-V"
                || f == "--help"
                || (f == "version" && matches!(basename(p), "go" | "docker"))
        }
        [p, v, c] if basename(p) == "kubectl" && v == "version" => c == "--client",
        [p, sub, f] if tool(p) => f == "--help" && !sub.starts_with('-'),
        _ => false,
    }
}

/// Flags that make a check tool write sources, watch forever, or depend on state outside
/// the repo (last-failed caches, interactive debuggers).
const BUILD_REFUSED: &[&str] = &[
    "--fix",
    "--fix-dry-run",
    "--unsafe-fixes",
    "--allow-dirty",
    "--allow-staged",
    "--write",
    "-w",
    "--watch",
    "--watchAll",
    "-u",
    "--update",
    "--updateSnapshot",
    "--update-snapshots",
    "--snapshot-update",
    "--lf",
    "--last-failed",
    "--ff",
    "--failed-first",
    "--sw",
    "--stepwise",
    "--nf",
    "--new-first",
    "--pdb",
    "--trace",
    "--ui",
    "--open",
    "-o",
    "--output",
    "--output-file",
    "-coverprofile",
    "-cpuprofile",
    "-memprofile",
    "-blockprofile",
    "-mutexprofile",
    "-outputdir",
    "-trace",
    "--bless",
    "--accept",
];

/// Test runners, linters and type checkers in check-only form (brief F1: "test runners in
/// read mode, linters, tsc --noEmit"). They may write build artifacts and caches, which
/// live in gitignored directories; a run that changes anything git sees is not stored
/// (the key after the run differs). `rtk lint`/`rtk vitest` are RTK's names for eslint
/// and `vitest run`. Runners started via `npx`, `pnpm exec`, `bunx`, `uv run`,
/// `poetry run` or `python -m` are unwrapped first.
pub fn build_check(argv: &[String]) -> bool {
    let Some(cmd) = argv.first() else {
        return false;
    };
    let args = &argv[1..];
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let tool = basename(cmd);
    // Runners that just start another tool.
    match (tool, a.as_slice()) {
        ("npx" | "bunx", [_, ..]) if !a[0].starts_with('-') => return build_check(args),
        ("pnpm" | "uv" | "poetry", ["exec" | "run", _, ..]) => return build_check(&args[1..]),
        (
            "python" | "python3",
            ["-m", "pytest" | "mypy" | "ruff" | "black" | "pylint" | "flake8", ..],
        ) => return build_check(&args[1..]),
        _ => {}
    }
    let refused = |x: &str| {
        BUILD_REFUSED
            .iter()
            .any(|f| x == *f || x.strip_prefix(f).is_some_and(|r| r.starts_with('=')))
    };
    if a.iter().any(|x| refused(x)) {
        return false;
    }
    let sub = a.first().copied().unwrap_or("");
    match tool {
        "cargo" => match sub {
            "test" | "check" | "clippy" => true,
            "nextest" => a.get(1) == Some(&"run"),
            "fmt" => a.contains(&"--check"),
            _ => false,
        },
        "go" => matches!(sub, "test" | "vet"),
        "gofmt" => a.iter().any(|x| *x == "-l" || *x == "-d"),
        "golangci-lint" => sub == "run",
        "pytest" | "py.test" | "mypy" | "pyright" | "flake8" | "pylint" | "jest" | "vitest"
        | "lint" | "eslint" => !(tool == "vitest" && sub == "watch"),
        "ruff" => match sub {
            "check" => true,
            "format" => a.iter().any(|x| *x == "--check" || *x == "--diff"),
            _ => false,
        },
        "black" => a.iter().any(|x| *x == "--check" || *x == "--diff"),
        "prettier" => a
            .iter()
            .any(|x| matches!(*x, "--check" | "-c" | "--list-different" | "-l")),
        "tsc" => {
            a.contains(&"--noEmit") && !a.iter().any(|x| matches!(*x, "-b" | "--build" | "--watch"))
        }
        "npm" | "pnpm" | "yarn" | "bun" => {
            sub == "test" || (matches!(sub, "run" | "run-script") && a.get(1) == Some(&"test"))
        }
        _ => false,
    }
}

/// Read-only queries of external state (containers, clusters, GitHub, registries).
pub fn external_read_only(argv: &[String]) -> bool {
    let Some(cmd) = argv.first() else {
        return false;
    };
    let a: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
    match (basename(cmd), a.as_slice()) {
        ("docker", ["ps" | "images" | "inspect", ..]) => true,
        ("docker", ["image" | "container", "ls" | "inspect", ..]) => true,
        ("kubectl", ["get" | "describe" | "api-resources", ..]) => !a
            .iter()
            .any(|x| matches!(*x, "-w" | "--watch" | "--watch-only") || x.starts_with("--watch=")),
        ("gh", ["pr", "list" | "view" | "diff" | "checks" | "status", ..])
        | ("gh", ["issue", "list" | "view" | "status", ..])
        | ("gh", ["run" | "release", "list" | "view", ..])
        | ("gh", ["repo", "view" | "list", ..]) => !a.iter().any(|x| *x == "--web" || *x == "-w"),
        ("gh", ["api", ..]) => !a.iter().any(|x| {
            matches!(
                *x,
                "-X" | "--method" | "-f" | "-F" | "--field" | "--raw-field" | "--input"
            ) || x.starts_with("--method=")
                || x.starts_with("-X")
                || x.starts_with("--field=")
                || x.starts_with("--raw-field=")
        }),
        ("npm", ["view" | "info" | "show", ..]) => true,
        _ => false,
    }
}

/// [`cacheable`] plus the repo-independent classes (M7) allowed by the config.
pub fn classify(argv: &[String], cache: &crate::config::CacheConfig) -> Option<InputClass> {
    if version_form(argv) {
        return cache.versions.then_some(InputClass::Version);
    }
    if external_read_only(argv) {
        let joined = argv.join(" ");
        let allowed = cache.external.iter().any(|a| {
            let a = a.trim();
            !a.is_empty() && (joined == a || joined.starts_with(&format!("{a} ")))
        });
        return allowed.then_some(InputClass::External);
    }
    cacheable(argv, &cache.allow)
}

/// Where `rma exec` can be inserted in a line: before a segment that is cacheable on its
/// own. `piped` = its stdout feeds a `|` (the hit header must then go to stderr, and a
/// pointer would corrupt the consumer's input).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrapPoint {
    pub segment: usize,
    pub start: usize,
    pub piped: bool,
}

/// Segments of a line that can each be wrapped, keeping the shell's `&& || ; |` semantics
/// (each wrapped segment behaves like the command it replaces). Only for lines that are
/// read-only as a whole, so no write window is needed. A segment reading a pipe
/// (`… | head`) is never wrapped: its output depends on its input. `Err` = why not.
pub fn wrap_points(
    p: &Parsed,
    cache: &crate::config::CacheConfig,
) -> Result<Vec<WrapPoint>, &'static str> {
    if p.unsupported.is_some() {
        return Err("unsupported-syntax");
    }
    if !is_read_only(p) {
        return Err("writes");
    }
    let mut points = Vec::new();
    for (i, seg) in p.segments.iter().enumerate() {
        let fed = i > 0 && p.separators[i - 1] == "|";
        let piped = p.separators.get(i).is_some_and(|s| s == "|");
        let redirects_ok = seg.redirects.iter().all(|r| {
            let dup = r.op.ends_with(">&");
            // Stdin from a heredoc is not in the cache key, like a pipe's input.
            harmless_redirect(r) && !(piped && dup) && !inline_stdin(r)
        });
        if !fed
            && seg.env.is_empty()
            && redirects_ok
            && classify(logical_argv(seg), cache).is_some()
        {
            points.push(WrapPoint {
                segment: i,
                start: seg.start,
                piped,
            });
        }
    }
    if points.is_empty() {
        return Err("not-cacheable");
    }
    Ok(points)
}

/// How the cache key must cover a command's inputs (see `cachekey`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputClass {
    /// Output depends only on git-visible state (git subcommands, `rg` respecting ignores).
    GitState,
    /// Reads the files named in its arguments.
    Files,
    /// Lists directory entries (non-recursive `ls`).
    Listing,
    /// Walks directory trees (`find`, `tree`, `grep -r`, `ls -R`, `rg --no-ignore`).
    Recursive,
    /// `<tool> --version` / `--help`: binary, environment and toolchain files (M7).
    Version,
    /// Repo-independent queries (`docker ps`, `kubectl get`, `gh pr list`, …), opt-in,
    /// short TTL (M7).
    External,
    /// Test runners, linters, type checkers ([`build_check`]): the whole working tree,
    /// plus toolchain and dependency-install markers that git doesn't see.
    Build,
}

/// Is this logical command cacheable, and how is its key built?
/// `allow` are prefixes such as `"git status"` or `"ls"`.
pub fn cacheable(argv: &[String], allow: &[String]) -> Option<InputClass> {
    if !read_only_argv(argv) {
        return None;
    }
    let joined = argv.join(" ");
    let allowed = allow.iter().any(|a| {
        let a = a.trim();
        joined == a || joined.starts_with(&format!("{a} "))
    });
    if !allowed {
        return None;
    }
    let cmd = basename(&argv[0]);
    let args = &argv[1..];
    let recursive_flag = |fs: &[&str]| {
        args.iter().any(|a| {
            fs.contains(&a.as_str())
                || (a.starts_with('-')
                    && !a.starts_with("--")
                    && fs.iter().any(|f| f.len() == 2 && a.contains(&f[1..])))
        })
    };
    if build_check(argv) {
        return Some(InputClass::Build);
    }
    Some(match cmd {
        // `tail -f` was excluded above; time-relative `find` predicates are not cacheable.
        "find"
            if has_flag(
                args,
                &[
                    "-mtime", "-mmin", "-atime", "-amin", "-ctime", "-cmin", "-newer", "-anewer",
                    "-cnewer", "-used", "-newermt",
                ],
            ) =>
        {
            return None
        }
        "git" => InputClass::GitState,
        "rg" if has_flag(
            args,
            &[
                "--no-ignore",
                "-u",
                "-uu",
                "-uuu",
                "--unrestricted",
                "--hidden",
                "--follow",
                "-L",
            ],
        ) =>
        {
            InputClass::Recursive
        }
        "rg" => InputClass::GitState,
        "find" | "tree" => InputClass::Recursive,
        "grep" | "egrep" | "fgrep"
            if recursive_flag(&["-r", "-R", "--recursive", "--dereference-recursive"]) =>
        {
            InputClass::Recursive
        }
        "ls" if recursive_flag(&["-R", "--recursive"]) => InputClass::Recursive,
        "ls" => InputClass::Listing,
        _ => InputClass::Files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        parse(line).segments[0].words.clone()
    }

    fn allow() -> Vec<String> {
        crate::config::CacheConfig::default().allow
    }

    fn class(line: &str) -> Option<InputClass> {
        let p = parse(line);
        let seg = p.single_simple()?;
        cacheable(logical_argv(seg), &allow())
    }

    #[test]
    fn quotes_and_escapes() {
        assert_eq!(
            words(r#"grep -n "a b" 'c d' e\ f"#),
            ["grep", "-n", "a b", "c d", "e f"]
        );
        assert_eq!(words(r#"echo "x\"y""#), ["echo", "x\"y"]);
        assert!(parse("echo 'oops").unsupported.is_some());
    }

    #[test]
    fn separators_and_segments() {
        let p = parse("git status && ls | head -5; wc -l a");
        assert_eq!(p.segments.len(), 4);
        assert_eq!(p.separators, ["&&", "|", ";"]);
        assert!(p.single_simple().is_none());
        assert!(parse("git status;").single_simple().is_some());
    }

    #[test]
    fn unsupported_constructs() {
        for line in [
            "echo $(rm -rf x)",
            "echo `id`",
            "(cd x && ls)",
            "{ ls; }",
            "sleep 1 &",
            "cat <<EOF\n$(rm -rf x)\nEOF",
            "cat <<EOF\n`id`\nEOF",
            "cat <<EOF\nno end",
            "cat <<EOF",
            "cat 0<<EOF\nx\nEOF",
            "&& ls",
            "diff <(ls a) <(ls b)",
            "ls |& cat",
            "ls |",
            r#"echo "$(id)""#,
        ] {
            assert!(parse(line).unsupported.is_some(), "{line}");
        }
    }

    #[test]
    fn heredocs_and_here_strings() {
        let cache = crate::config::CacheConfig::default();
        // The body is skipped; what follows it is parsed as usual.
        let p = parse("python3 - <<'EOF'\nopen('x','w').write('$(rm)')\nEOF\ngit status");
        assert!(p.unsupported.is_none(), "{:?}", p.unsupported);
        assert_eq!(p.segments.len(), 2);
        assert_eq!(p.segments[0].redirects[0].op, "<<");
        assert_eq!(p.segments[1].words, ["git", "status"]);
        assert_eq!(wrap_points(&p, &cache), Err("writes"), "python3 may write");

        assert_eq!(
            wrap_points(&parse("cat > f.go <<EOF\npackage x\nEOF"), &cache),
            Err("writes")
        );
        // Bodies start after the line's newline, in order; `<<-` strips leading tabs.
        let p = parse("cat <<A && cat <<-B\na\nA\n\tb\n\tB\nls");
        assert!(p.unsupported.is_none(), "{:?}", p.unsupported);
        assert_eq!(p.separators, ["&&", ";"]);
        assert_eq!(p.segments[2].words, ["ls"]);
        // Read-only, but stdin from the line is not in the cache key: only `ls` is wrapped.
        let points = wrap_points(&p, &cache).unwrap();
        assert_eq!(points.iter().map(|w| w.segment).collect::<Vec<_>>(), [2]);
        assert!(is_read_only(&parse("grep -c x <<< \"a x\"")));
        assert_eq!(
            wrap_points(&parse("grep -c x <<< abc"), &cache),
            Err("not-cacheable")
        );
    }

    #[test]
    fn read_only_command_substitution() {
        let cache = crate::config::CacheConfig::default();
        for line in [
            r#"grep -n x $(git ls-files '*.rs')"#,
            r#"echo "proxy pid=$(pgrep -x rma | head -1)""#,
            r#"f=$(grep -rl 'type X' src); sed -n 1,5p $f"#,
            "echo $(echo $(pwd))",
        ] {
            let p = parse(line);
            if line.contains("pgrep") {
                assert!(
                    p.unsupported.is_some(),
                    "pgrep is not known read-only: {line}"
                );
                continue;
            }
            assert!(p.unsupported.is_none(), "{line}: {:?}", p.unsupported);
            assert!(is_read_only(&p), "{line}");
        }
        let p = parse(r#"grep -n x $(git ls-files '*.rs')"#);
        assert_eq!(p.segments.len(), 1);
        assert!(p.segments[0].has_expansion);
        assert!(wrap_points(&p, &cache).is_ok());
        for bad in [
            "echo $(rm -rf x)",
            r#"echo "$(touch f)""#,
            "echo $(ls > f)",
            "echo $((1 + 2))",
            "echo $(ls",
            "echo $(cat <<EOF\n$(rm x)\nEOF\n)",
        ] {
            assert!(parse(bad).unsupported.is_some(), "{bad}");
        }
    }

    #[test]
    fn background_friendly_reads() {
        for ok in [
            "sleep 15",
            "gh run watch 123 --exit-status",
            "curl -sS -m 15 -w '%{http_code}' https://x",
            "curl -H 'A: b' --data @f https://x",
        ] {
            assert!(is_read_only(&parse(ok)), "{ok}");
        }
        for bad in [
            "curl -o out https://x",
            "curl -sSLo out https://x",
            "curl -O https://x/f",
            "curl --output=f https://x",
            "curl -c jar https://x",
            "curl -K cfg https://x",
            "curl -w '%output{f}' https://x",
            "gh run rerun 1",
        ] {
            assert!(!is_read_only(&parse(bad)), "{bad}");
        }
        let cache = crate::config::CacheConfig::default();
        assert_eq!(wrap_points(&parse("sleep 1"), &cache), Err("not-cacheable"));
    }

    #[test]
    fn assignment_before_and_or_pipe() {
        let cache = crate::config::CacheConfig::default();
        let p = parse("S=/tmp/x && git status");
        assert!(p.unsupported.is_none());
        assert_eq!(p.segments[0].env, ["S=/tmp/x"]);
        assert!(is_read_only(&p));
        let points = wrap_points(&p, &cache).unwrap();
        assert_eq!(points.iter().map(|w| w.segment).collect::<Vec<_>>(), [1]);
        assert!(!is_read_only(&parse("S=/tmp/x && rm -rf $S")));
        assert!(
            !is_read_only(&parse("S=x > out && ls")),
            "redirect truncates out"
        );
    }

    #[test]
    fn redirects_and_env() {
        let p = parse("FOO=1 git log 2>/dev/null > out.txt");
        let s = &p.segments[0];
        assert_eq!(s.env, ["FOO=1"]);
        assert_eq!(s.words, ["git", "log"]);
        assert_eq!(s.redirects.len(), 2);
        assert_eq!(s.redirects[0].op, "2>");
        assert_eq!(s.redirects[1].target, "out.txt");
        assert!(!is_read_only(&p), "> out.txt writes");
        assert!(is_read_only(&parse("git log 2>/dev/null")));
        assert!(is_read_only(&parse("git log 2>&1 | head")));
        assert!(!is_read_only(&parse("ls &> log.txt")));
        assert!(p.single_simple().is_none());
    }

    #[test]
    fn variables_are_kept_and_flagged() {
        let p = parse("ls $HOME");
        assert!(p.segments[0].has_expansion);
        assert_eq!(p.segments[0].words[1], "$HOME");
    }

    #[test]
    fn read_only_classification() {
        for ro in [
            "git status",
            "rtk git status",
            "git log --oneline -5",
            "git diff HEAD~1",
            "git branch -a",
            "ls -la src",
            "rtk read src/main.rs",
            "grep -rn foo src | head -20",
            "find . -name '*.rs'",
            "cat a b | wc -l",
            "cd sub && git status",
        ] {
            assert!(is_read_only(&parse(ro)), "{ro}");
        }
        for w in [
            "cargo build",
            "rtk cargo build",
            "git commit -m x",
            "git branch new-feature",
            "git diff --output=x.patch",
            "git checkout main",
            "git stash",
            "git -C other status",
            "find . -delete",
            "find . -name x -exec rm {} ;",
            "sort -o out in",
            "uniq in out",
            "tree -o out.txt",
            "rg --pre ./script foo",
            "sed -i s/a/b/ f",
            "tail -f log",
            "npm install",
            "rm -rf target",
            "touch x",
            "echo hi > f",
            "",
        ] {
            assert!(!is_read_only(&parse(w)), "{w:?}");
        }
    }

    #[test]
    fn cacheable_classes() {
        assert_eq!(class("rtk git status"), Some(InputClass::GitState));
        assert_eq!(class("rtk rg foo"), Some(InputClass::GitState));
        assert_eq!(class("rtk rg --no-ignore foo"), Some(InputClass::Recursive));
        assert_eq!(class("rtk read src/lib.rs"), Some(InputClass::Files));
        assert_eq!(class("rtk ls src"), Some(InputClass::Listing));
        assert_eq!(class("rtk ls -laR src"), Some(InputClass::Recursive));
        assert_eq!(class("rtk grep -rn foo src"), Some(InputClass::Recursive));
        assert_eq!(class("rtk grep -n foo a.rs"), Some(InputClass::Files));
        assert_eq!(
            class("rtk find src -name '*.rs'"),
            Some(InputClass::Recursive)
        );
        assert_eq!(class("rtk find . -mmin -5"), None, "time-relative");
        assert_eq!(class("rtk cargo test"), Some(InputClass::Build));
        assert_eq!(class("rtk cargo build"), None, "not read-only");
        assert_eq!(class("rtk git push"), None);
        assert_eq!(
            class("rtk git rev-parse HEAD"),
            None,
            "read-only but not allowlisted"
        );
        assert_eq!(class("rtk git status | head"), None, "not simple");
        assert_eq!(class("FOO=1 rtk git status"), None, "env prefix");
        assert_eq!(class("rtk git status > s.txt"), None, "redirect");
        assert_eq!(class("rtk tail -f log"), None);
    }

    #[test]
    fn allow_matches_whole_words_only() {
        let allow = vec!["git log".to_string()];
        let argv = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert!(cacheable(&argv("git log -5"), &allow).is_some());
        assert!(cacheable(&argv("git log"), &allow).is_some());
        assert!(cacheable(&argv("git logx"), &allow).is_none());
        assert!(cacheable(&argv("git status"), &allow).is_none());
    }
}

#[cfg(test)]
mod wrap_tests {
    use super::*;

    fn allow() -> Vec<String> {
        crate::config::CacheConfig::default().allow
    }

    fn points(line: &str) -> Result<Vec<(String, bool)>, &'static str> {
        let p = parse(line);
        wrap_points(&p, &crate::config::CacheConfig::default()).map(|v| {
            v.into_iter()
                .map(|w| {
                    (
                        line[w.start..]
                            .split_whitespace()
                            .take(2)
                            .collect::<Vec<_>>()
                            .join(" "),
                        w.piped,
                    )
                })
                .collect()
        })
    }

    #[test]
    fn segment_offsets_point_at_the_segment() {
        let line = "rtk git status && é=1 ls | head -3 ; 2>/dev/null rg x";
        let p = parse(line);
        let starts: Vec<&str> = p.segments.iter().map(|s| &line[s.start..]).collect();
        assert!(starts[0].starts_with("rtk git"));
        assert!(starts[1].starts_with("é=1") || starts[1].starts_with("ls"));
        assert!(starts[2].starts_with("head -3"));
        assert!(starts[3].starts_with("2>/dev/null rg"));
    }

    #[test]
    fn chains_wrap_each_independent_read_only_segment() {
        assert_eq!(
            points("rtk git status && git ls-files | head -100 && rtk rg -n \"Cache Begin\" .")
                .unwrap(),
            vec![
                ("rtk git".into(), false),
                ("git ls-files".into(), true),
                ("rtk rg".into(), false),
            ]
        );
        // Pipe consumers and env-prefixed segments are not wrapped; the rest still is.
        assert_eq!(
            points("cat a.txt | grep x; LC_ALL=C ls").unwrap(),
            vec![("cat a.txt".into(), true)]
        );
        // stderr merged into a pipe would carry the hit header into the consumer.
        assert_eq!(points("git log 2>&1 | head"), Err("not-cacheable"));
        assert_eq!(points("git log 2>/dev/null | head").unwrap().len(), 1);
    }

    #[test]
    fn lines_with_any_write_are_not_wrapped() {
        assert_eq!(points("git status && touch x"), Err("writes"));
        assert_eq!(points("rg x > out.txt"), Err("writes"));
        assert_eq!(points("echo $(rm -rf x)"), Err("unsupported-syntax"));
        assert_eq!(points("echo hi && pwd"), Err("not-cacheable"));
    }

    #[test]
    fn sed_only_in_print_range_form() {
        let v = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert!(read_only_argv(&v("sed -n 80,100p crates/x.rs")));
        assert!(read_only_argv(&v("sed -n 5p a b")));
        assert!(read_only_argv(&v("sed -n 10,$p f")));
        assert!(!read_only_argv(&v("sed -i s/a/b/ f")));
        assert!(!read_only_argv(&v("sed -n 1w out f")));
        assert!(!read_only_argv(&v("sed -n 1,2p -i f")));
        assert!(!read_only_argv(&v("sed s/a/b/ f")));
        assert_eq!(
            cacheable(&v("sed -n 1,5p f"), &allow()),
            Some(InputClass::Files)
        );
    }
}

#[cfg(test)]
mod external_tests {
    use super::*;
    use crate::config::CacheConfig;

    fn v(s: &str) -> Vec<String> {
        s.split(' ').map(String::from).collect()
    }

    #[test]
    fn version_and_help_forms() {
        for ok in [
            "cargo --version",
            "rg -V",
            "node --help",
            "cargo build --help",
            "go version",
            "kubectl version --client",
        ] {
            assert!(version_form(&v(ok)), "{ok}");
        }
        for no in [
            "du -h",
            "ls --version",
            "cargo --version --verbose",
            "kubectl version",
            "make -h",
        ] {
            assert!(!version_form(&v(no)), "{no}");
        }
    }

    #[test]
    fn external_queries_are_read_only_only_in_their_query_forms() {
        for ok in [
            "docker ps -a",
            "kubectl get pods -n x",
            "gh pr list",
            "gh api repos/o/r/pulls",
            "npm view react version",
        ] {
            assert!(external_read_only(&v(ok)), "{ok}");
        }
        for no in [
            "docker run x",
            "kubectl get pods -w",
            "kubectl delete pod x",
            "gh pr create",
            "gh pr view 1 --web",
            "gh api -X POST repos/o/r/issues",
            "gh api repos/o/r/issues -f title=x",
            "gh api --method=DELETE x",
            "npm install",
        ] {
            assert!(!external_read_only(&v(no)), "{no}");
            assert!(!read_only_argv(&v(no)), "{no}");
        }
    }

    #[test]
    fn external_commands_are_opt_in_versions_on_by_default() {
        let mut c = CacheConfig::default();
        assert_eq!(
            classify(&v("cargo --version"), &c),
            Some(InputClass::Version)
        );
        assert_eq!(classify(&v("docker ps"), &c), None, "opt-in");
        c.external = vec!["docker ps".into(), "gh pr".into()];
        assert_eq!(classify(&v("docker ps -a"), &c), Some(InputClass::External));
        assert_eq!(classify(&v("gh pr list"), &c), Some(InputClass::External));
        assert_eq!(classify(&v("gh pr create"), &c), None, "not read-only");
        assert_eq!(classify(&v("kubectl get pods"), &c), None, "not listed");
        c.versions = false;
        assert_eq!(classify(&v("cargo --version"), &c), None);
    }
    #[test]
    fn test_runners_linters_and_type_checkers_in_check_form() {
        let c = CacheConfig::default();
        for yes in [
            "cargo test",
            "cargo test -p rma-core -- --nocapture",
            "cargo clippy --all-targets -- -D warnings",
            "cargo check",
            "cargo nextest run",
            "cargo fmt --check",
            "go test ./...",
            "go vet ./...",
            "pytest -q tests/",
            "python -m pytest -x",
            "uv run pytest",
            "mypy src",
            "ruff check .",
            "ruff format --check",
            "black --check .",
            "tsc --noEmit",
            "npx tsc --noEmit -p .",
            "lint src",
            "eslint .",
            "prettier --check .",
            "jest",
            "vitest",
            "npm test",
            "npm run test",
            "pnpm test",
        ] {
            assert_eq!(classify(&v(yes), &c), Some(InputClass::Build), "{yes}");
            assert!(read_only_argv(&v(yes)), "{yes}");
        }
        for no in [
            "cargo build",
            "cargo clippy --fix",
            "cargo clippy --fix --allow-dirty",
            "cargo fmt",
            "go test -coverprofile=c.out ./...",
            "go test -o t.bin",
            "go build",
            "pytest --lf",
            "pytest --snapshot-update",
            "ruff check --fix .",
            "ruff format .",
            "black .",
            "eslint --fix .",
            "prettier --write .",
            "tsc",
            "tsc -b --noEmit",
            "jest -u",
            "jest --watch",
            "vitest watch",
            "vitest -u",
            "npm run build",
            "npx cowsay hi",
        ] {
            assert_ne!(classify(&v(no), &c), Some(InputClass::Build), "{no}");
        }
    }

    #[test]
    fn wrapped_lines_are_judged_by_the_wrapped_commands() {
        let ro = |l: &str| is_read_only_unwrapped(&parse(l));
        assert!(ro(
            "/x/rma exec --session s --agent a --tool-use t -- rtk git status \
             && /x/rma exec --session s --agent a --tool-use t --piped -- git ls-files | head -100 \
             && echo --- && rma exec --session s -- sed -n 1,5p a.rs"
        ));
        assert!(!ro("rma exec --session s -- git status && rm -rf x"));
        assert!(!ro("rma exec --session s -- git commit -m x"));
        assert!(!ro("rma exec --session s -- cat a > b"));
        assert!(!ro("rma exec --session s git status"), "no `--`: not ours");
    }
}
