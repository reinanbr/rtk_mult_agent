//! F5: a compact, deterministic map of a repository's files, shared by every agent, so
//! subagents don't each spend calls (and tokens) on `ls`/`find`/`tree` to orient themselves.
//!
//! Built from `git ls-files` (tracked + untracked, ignore rules applied), so ignored
//! trees (`target/`, `node_modules/`) never show up. Output is capped at `max_chars`;
//! detail is reduced in steps (full file lists → per-directory counts → shallow counts)
//! rather than cut mid-way.

pub mod api;
pub mod related;

use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

/// Files that tell an agent how the project is built and organized.
const KEY_FILES: &[&str] = &[
    "README.md",
    "README",
    "CLAUDE.md",
    "AGENTS.md",
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "pom.xml",
    "build.gradle",
    "pubspec.yaml",
    "Makefile",
    "CMakeLists.txt",
    "Gemfile",
    "composer.json",
    "docker-compose.yml",
    "Dockerfile",
];

/// Files listed per directory before "+N more".
const PER_DIR: usize = 12;

#[derive(Debug, Clone, PartialEq)]
pub struct RepoMap {
    pub text: String,
    pub files: usize,
    /// Detail level used: 0 = file lists, 1 = per-directory counts, 2 = shallow counts.
    pub level: u8,
}

pub(crate) fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .context("run git")?;
    if !out.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

/// Map of the repo at `root` (its top level).
pub fn build(root: &Path, max_chars: usize) -> Result<RepoMap> {
    let raw = git(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    let mut paths: Vec<String> = raw
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    paths.sort();
    paths.dedup();
    let head = git(root, &["rev-parse", "--short", "HEAD"])
        .ok()
        .map(|h| String::from_utf8_lossy(&h).trim().to_string())
        .filter(|h| !h.is_empty())
        .map(|h| match work_state(root) {
            Some(st) => format!("{h} ({st})"),
            None => h,
        });
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".into());
    let files = file_info(root, &paths);
    Ok(render_files(&name, head.as_deref(), &files, max_chars))
}

/// Source files read for symbols (the rest still get sizes).
const MAX_SYMBOL_FILES: usize = 3_000;
/// Source files larger than this are not read for symbols.
const MAX_SYMBOL_BYTES: u64 = 256 * 1024;

/// What the map shows about one file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileInfo {
    pub path: String,
    pub bytes: u64,
    /// Public item names (line-based, see [`api`]); empty when not a source file.
    pub symbols: Vec<String>,
    /// A Rust file with an inline `#[cfg(test)]` module.
    pub inline_tests: bool,
}

fn file_info(root: &Path, paths: &[String]) -> Vec<FileInfo> {
    let mut read = 0usize;
    paths
        .iter()
        .map(|p| {
            let full = root.join(p);
            let bytes = std::fs::metadata(&full).map(|m| m.len()).unwrap_or(0);
            let mut f = FileInfo {
                path: p.clone(),
                bytes,
                ..Default::default()
            };
            if bytes <= MAX_SYMBOL_BYTES && read < MAX_SYMBOL_FILES {
                let is_src = p.rsplit_once('.').is_some_and(|(_, e)| {
                    matches!(
                        e,
                        "rs" | "go"
                            | "ts"
                            | "tsx"
                            | "mts"
                            | "cts"
                            | "js"
                            | "jsx"
                            | "mjs"
                            | "cjs"
                            | "py"
                    )
                });
                if is_src {
                    if let Ok(text) = std::fs::read_to_string(&full) {
                        read += 1;
                        f.inline_tests = p.ends_with(".rs") && text.contains("#[cfg(test)]");
                        f.symbols = api::names(p, &text).unwrap_or_default();
                    }
                }
            }
            f
        })
        .collect()
}

/// Most maps kept in the shared cache directory (oldest removed first).
const MAX_CACHED_MAPS: usize = 64;

/// [`build`], shared through `cache_dir` by every session on the same repo state.
///
/// The map depends only on the path list (HEAD tree, index, untracked non-ignored files)
/// and HEAD, all of which `git status --porcelain=v2 --branch --untracked-files=all`
/// determines; that output (plus root and size limit) is the key. Returns the map and
/// whether it came from the cache. Any cache problem falls back to building.
pub fn build_shared(root: &Path, max_chars: usize, cache_dir: &Path) -> Result<(RepoMap, bool)> {
    shared(root, "map", max_chars, cache_dir, || build(root, max_chars))
}

/// [`api::build`], shared the same way (keyed by the dependency repo's own state).
pub fn api_shared(root: &Path, max_chars: usize, cache_dir: &Path) -> Result<(RepoMap, bool)> {
    shared(root, "api", max_chars, cache_dir, || {
        api::build(root, max_chars)
    })
}

fn shared(
    root: &Path,
    kind: &str,
    max_chars: usize,
    cache_dir: &Path,
    make: impl FnOnce() -> Result<RepoMap>,
) -> Result<(RepoMap, bool)> {
    let Some(digest) = state_key(root, kind, max_chars) else {
        return Ok((make()?, false));
    };
    let file = cache_dir.join(format!("{}.map", &digest[..32]));
    if let Ok(text) = std::fs::read_to_string(&file) {
        if let Some((meta, text)) = text.split_once('\n') {
            if let Some((files, level)) = meta.split_once(' ') {
                if let (Ok(files), Ok(level)) = (files.parse(), level.parse()) {
                    let m = RepoMap {
                        text: text.to_string(),
                        files,
                        level,
                    };
                    return Ok((m, true));
                }
            }
        }
    }
    let m = make()?;
    let _ = store_map(cache_dir, &file, &m);
    Ok((m, false))
}

/// M7: the repos `root` depends on (no `name`), or the API map of one of them, matched by
/// name or by directory name. Only detected or configured directories are served.
pub fn deps_map(
    root: &Path,
    manual: &[String],
    name: Option<&str>,
    max_chars: usize,
    cache_dir: &Path,
) -> Result<String> {
    let related = related::detect(root, manual);
    let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else {
        if related.is_empty() {
            return Ok(
                "No related repos: no Cargo path/git dependency, go.mod local replace or \
                       package.json file:/link:/workspace: dependency outside this repo, and no \
                       [map] related entry in the config.\n"
                    .into(),
            );
        }
        return Ok(related::summary(&related));
    };
    let found = related.iter().find(|r| r.name == name).or_else(|| {
        related
            .iter()
            .find(|r| r.path.file_name().is_some_and(|f| f == name) || r.path == Path::new(name))
    });
    let Some(r) = found else {
        let names: Vec<&str> = related.iter().map(|r| r.name.as_str()).collect();
        bail!(
            "no related repo named {name:?} (known: {})",
            names.join(", ")
        );
    };
    let (m, _) = api_shared(&r.path, max_chars, cache_dir)?;
    Ok(format!("[{}: {}]\n{}", r.name, r.via, m.text))
}

/// Key of `root`'s current state for a cached map: git status (scoped to `root`) plus, for
/// API maps, the contents of changed files; outside git, the contents of every source
/// file. `None` (don't cache) when the state can't be read within the limits.
fn state_key(root: &Path, kind: &str, max_chars: usize) -> Option<String> {
    let mut h = blake3::Hasher::new();
    h.update(b"rma-map-v3\0");
    h.update(kind.as_bytes());
    h.update(b"\0");
    h.update(root.as_os_str().as_encoded_bytes());
    h.update(&(max_chars as u64).to_le_bytes());
    let top = git(root, &["rev-parse", "--show-toplevel"]).ok();
    if let Some(top) = top {
        let top = std::path::PathBuf::from(String::from_utf8_lossy(&top).trim());
        let status = git(
            root,
            &[
                "status",
                "--porcelain=v2",
                "-z",
                "--branch",
                "--untracked-files=all",
                "--",
                ".",
            ],
        )
        .ok()?;
        h.update(&status);
        // Both maps read file contents (sizes, symbols): modified files must change the
        // key, and the status line of an already-modified file doesn't change when it is
        // edited again.
        {
            for p in dirty_paths(&status) {
                h.update(p.as_bytes());
                match std::fs::read(top.join(&p)) {
                    Ok(b) => h.update(blake3::hash(&b).as_bytes()),
                    Err(_) => h.update(b"-"),
                };
            }
        }
    } else if kind == "api" {
        let mut budget: u64 = 64 << 20;
        for f in api::source_files(root).ok()? {
            let b = std::fs::read(root.join(&f)).ok()?;
            budget = budget.checked_sub(b.len() as u64)?;
            h.update(f.as_bytes());
            h.update(blake3::hash(&b).as_bytes());
        }
    } else {
        return None;
    }
    Some(h.finalize().to_hex().to_string())
}

/// Paths named in a `git status --porcelain=v2 -z` output (changed and untracked).
/// One short line to orient an agent without a map: repo name, branch and working-tree
/// state, and the top-level entries with file counts (`crates/ (41)`). Cheap: one
/// `git ls-files` and one `git status`.
pub fn orientation(root: &Path, max_chars: usize) -> Option<String> {
    let raw = git(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )
    .ok()?;
    let mut top: BTreeMap<String, usize> = BTreeMap::new();
    let mut files = 0;
    for p in raw.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let p = String::from_utf8_lossy(p);
        files += 1;
        let key = match p.split_once('/') {
            Some((d, _)) => format!("{d}/"),
            None => p.into_owned(),
        };
        *top.entry(key).or_default() += 1;
    }
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".into());
    let state = work_state(root).unwrap_or_default();
    let mut s = format!("[rma] repo {name}: {state}; {files} files. Top level:");
    for (shown, (k, n)) in top.iter().enumerate() {
        let item = if k.ends_with('/') {
            format!(" {k} ({n})")
        } else {
            format!(" {k}")
        };
        if s.len() + item.len() + 12 > max_chars {
            s.push_str(&format!(" +{} more", top.len() - shown));
            break;
        }
        s.push_str(&item);
    }
    Some(s)
}

/// Branch and working-tree state, so agents need no `git status` to orient themselves:
/// `on main, working tree clean` / `on main, 2 changed: a.rs b.rs`.
fn work_state(root: &Path) -> Option<String> {
    let status = git(
        root,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--untracked-files=all",
        ],
    )
    .ok()?;
    Some(describe_state(&status))
}

fn describe_state(status: &[u8]) -> String {
    let branch = status
        .split(|b| *b == 0)
        .filter_map(|i| {
            String::from_utf8_lossy(i)
                .strip_prefix("# branch.head ")
                .map(str::to_owned)
        })
        .next()
        .unwrap_or_else(|| "(detached)".into());
    let dirty = dirty_paths(status);
    if dirty.is_empty() {
        return format!("on {branch}, working tree clean");
    }
    const SHOWN: usize = 8;
    let mut s = format!(
        "on {branch}, {} changed or untracked: {}",
        dirty.len(),
        dirty
            .iter()
            .take(SHOWN)
            .cloned()
            .collect::<Vec<_>>()
            .join(" ")
    );
    if dirty.len() > SHOWN {
        s.push_str(&format!(" +{}", dirty.len() - SHOWN));
    }
    s
}

fn dirty_paths(status: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut items = status.split(|b| *b == 0).filter(|i| !i.is_empty());
    while let Some(item) = items.next() {
        let line = String::from_utf8_lossy(item);
        let take = |n: usize| line.splitn(n, ' ').nth(n - 1).map(str::to_owned);
        match item[0] {
            b'1' => out.extend(take(9)),
            b'2' => {
                out.extend(take(10));
                items.next();
            }
            b'u' => out.extend(take(11)),
            b'?' => out.extend(take(2)),
            _ => {}
        }
    }
    out
}

fn store_map(dir: &Path, file: &Path, m: &RepoMap) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let tmp = dir.join(format!(".tmp-{}", std::process::id()));
    std::fs::write(&tmp, format!("{} {}\n{}", m.files, m.level, m.text))?;
    std::fs::rename(&tmp, file)?;
    let mut maps: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "map"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    if maps.len() > MAX_CACHED_MAPS {
        maps.sort();
        for (_, p) in &maps[..maps.len() - MAX_CACHED_MAPS] {
            let _ = std::fs::remove_file(p);
        }
    }
    Ok(())
}

fn split(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(i) => (&path[..i], &path[i + 1..]),
        None => ("", path),
    }
}

fn ext_summary(paths: &[String]) -> String {
    let mut by_ext: BTreeMap<String, usize> = BTreeMap::new();
    for p in paths {
        let (_, file) = split(p);
        let ext = match file.rfind('.') {
            Some(i) if i > 0 => file[i + 1..].to_ascii_lowercase(),
            _ => "(none)".into(),
        };
        *by_ext.entry(ext).or_default() += 1;
    }
    let mut v: Vec<_> = by_ext.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v.iter()
        .take(8)
        .map(|(e, n)| format!("{e} {n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn human_size(b: u64) -> String {
    match b {
        0..=1023 => format!("{b}B"),
        1024..=1_048_575 => format!("{}K", b.div_ceil(1024)),
        _ => format!("{:.1}M", b as f64 / 1_048_576.0),
    }
}

/// Files that start a program: binaries, servers, CLIs (path conventions only).
fn is_entry_point(path: &str) -> bool {
    let (dir, file) = split(path);
    let parent = dir.rsplit('/').next().unwrap_or(dir);
    let grand = dir.rsplit('/').nth(1).unwrap_or("");
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    let ext = file.rsplit_once('.').map_or("", |(_, e)| e);
    let shallow = dir.matches('/').count() < 3;
    match ext {
        "rs" => (file == "main.rs" && parent == "src") || parent == "bin" && grand == "src",
        "go" => file == "main.go" && (dir.is_empty() || grand == "cmd" || parent == "cmd"),
        "py" => {
            matches!(
                stem,
                "__main__" | "manage" | "main" | "app" | "wsgi" | "asgi" | "cli"
            ) && shallow
        }
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => {
            matches!(stem, "index" | "main" | "server" | "app" | "cli")
                && (dir.is_empty() || parent == "src" || parent == "bin")
                && !dir.contains("node_modules")
                && shallow
        }
        "java" => file == "Main.java" || file == "Application.java",
        "cs" => file == "Program.cs",
        _ => false,
    }
}

fn header(name: &str, head: Option<&str>, files: &[FileInfo], level: u8) -> String {
    let detail = ["file lists", "per-directory counts", "top-level counts"][level as usize];
    let total: u64 = files.iter().map(|f| f.bytes).sum();
    let paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
    let usage = if level == 0 {
        "This is the complete file list and git state: no need to run ls, find, tree, \
         git ls-files or git status to explore; read or search the files you need."
    } else {
        "Use it to pick files to read instead of listing directories."
    };
    let mut h = format!(
        "[rma repo map: {name}, {} files, {}{}; {detail}; ignored files excluded. \
         {usage} [NK] = file size when 16K or more.]\n",
        files.len(),
        human_size(total),
        head.map(|h| format!(", HEAD {h}")).unwrap_or_default()
    );
    h.push_str(&format!("types: {}\n", ext_summary(&paths)));
    let keys: Vec<&str> = paths
        .iter()
        .map(String::as_str)
        .filter(|p| {
            let (dir, file) = split(p);
            KEY_FILES.contains(&file) && dir.matches('/').count() < 2
        })
        .take(20)
        .collect();
    if !keys.is_empty() {
        h.push_str(&format!("key files: {}\n", keys.join(" ")));
    }
    let entries: Vec<&str> = paths
        .iter()
        .map(String::as_str)
        .filter(|p| is_entry_point(p) && !api::is_test_path(p))
        .collect();
    if !entries.is_empty() {
        let more = entries.len().saturating_sub(15);
        h.push_str(&format!(
            "entry points: {}",
            entries[..entries.len().min(15)].join(" ")
        ));
        if more > 0 {
            h.push_str(&format!(" +{more} more"));
        }
        h.push('\n');
    }
    // Test locations: directories holding test files, with counts.
    let mut tests: BTreeMap<&str, usize> = BTreeMap::new();
    for p in paths.iter().filter(|p| api::is_test_path(p)) {
        *tests.entry(split(p).0).or_default() += 1;
    }
    let inline = files.iter().filter(|f| f.inline_tests).count();
    if !tests.is_empty() || inline > 0 {
        let mut v: Vec<String> = tests
            .iter()
            .take(12)
            .map(|(d, n)| format!("{} ({n})", dir_label(d)))
            .collect();
        if tests.len() > 12 {
            v.push(format!("+{} dirs", tests.len() - 12));
        }
        if inline > 0 {
            v.push(format!("inline #[cfg(test)] in {inline} .rs files"));
        }
        h.push_str(&format!("tests: {}\n", v.join(", ")));
    }
    h
}

fn by_dir(files: &[FileInfo], depth: Option<usize>) -> BTreeMap<String, Vec<&FileInfo>> {
    let mut m: BTreeMap<String, Vec<&FileInfo>> = BTreeMap::new();
    for f in files {
        let (dir, _) = split(&f.path);
        let dir = match depth {
            Some(d) => dir.split('/').take(d).collect::<Vec<_>>().join("/"),
            None => dir.to_string(),
        };
        m.entry(dir).or_default().push(f);
    }
    m
}

fn dir_label(d: &str) -> String {
    if d.is_empty() {
        "./".into()
    } else {
        format!("{d}/")
    }
}

/// Files shown with their size.
const BIG_FILE: u64 = 16 * 1024;
/// Symbol names listed per file before "+N".
const SYMBOLS_PER_FILE: usize = 10;

/// Pure rendering from a path list only (no sizes or symbols).
pub fn render(name: &str, head: Option<&str>, paths: &[String], max_chars: usize) -> RepoMap {
    let files: Vec<FileInfo> = paths
        .iter()
        .map(|p| FileInfo {
            path: p.clone(),
            ..Default::default()
        })
        .collect();
    render_files(name, head, &files, max_chars)
}

/// Pure rendering (tested without git). The directory part degrades in steps to fit;
/// public symbols are then added per file while room is left.
pub fn render_files(
    name: &str,
    head: Option<&str>,
    files: &[FileInfo],
    max_chars: usize,
) -> RepoMap {
    let attempts: [(u8, Option<usize>); 4] = [(0, None), (1, None), (2, Some(2)), (2, Some(1))];
    let mut last = String::new();
    for (level, depth) in attempts {
        let mut t = header(name, head, files, level);
        for (dir, fs) in by_dir(files, depth) {
            let size: u64 = fs.iter().map(|f| f.bytes).sum();
            let size = if size > 0 {
                format!(" [{}]", human_size(size))
            } else {
                String::new()
            };
            if level == 0 {
                let shown: Vec<String> = fs
                    .iter()
                    .take(PER_DIR)
                    .map(|f| {
                        let (_, file) = split(&f.path);
                        if f.bytes >= BIG_FILE {
                            format!("{file}[{}]", human_size(f.bytes))
                        } else {
                            file.to_string()
                        }
                    })
                    .collect();
                let more = fs.len().saturating_sub(PER_DIR);
                t.push_str(&format!("{}{size} {}", dir_label(&dir), shown.join(" ")));
                if more > 0 {
                    t.push_str(&format!(" +{more} more"));
                }
                t.push('\n');
            } else {
                t.push_str(&format!("{} ({}){size}\n", dir_label(&dir), fs.len()));
            }
        }
        if t.len() <= max_chars {
            add_symbols(&mut t, files, max_chars);
            return RepoMap {
                text: t,
                files: files.len(),
                level,
            };
        }
        last = t;
    }
    // Still too long: cut at a line boundary and say so.
    let mut cut = last[..max_chars.min(last.len())].rfind('\n').unwrap_or(0);
    let note = "[rma repo map truncated]\n";
    while cut > 0 && cut + note.len() > max_chars {
        cut = last[..cut].rfind('\n').unwrap_or(0);
    }
    let mut text = last[..cut + usize::from(cut > 0)].to_string();
    text.push_str(note);
    RepoMap {
        text,
        files: files.len(),
        level: 2,
    }
}

/// Append `path: Name Name +N` lines while they fit, then say how many were left out.
fn add_symbols(t: &mut String, files: &[FileInfo], max_chars: usize) {
    let with: Vec<&FileInfo> = files.iter().filter(|f| !f.symbols.is_empty()).collect();
    if with.is_empty() {
        return;
    }
    let title =
        "public symbols (line-based; MCP rma_map or `rma map --api <dir>` for signatures):\n";
    let tail_room = 64;
    if t.len() + title.len() + tail_room > max_chars {
        return;
    }
    t.push_str(title);
    let mut shown = 0usize;
    for f in &with {
        let mut line = format!(
            "{}: {}",
            f.path,
            f.symbols[..f.symbols.len().min(SYMBOLS_PER_FILE)].join(" ")
        );
        if f.symbols.len() > SYMBOLS_PER_FILE {
            line.push_str(&format!(" +{}", f.symbols.len() - SYMBOLS_PER_FILE));
        }
        line.push('\n');
        if t.len() + line.len() + tail_room > max_chars {
            break;
        }
        t.push_str(&line);
        shown += 1;
    }
    if shown < with.len() {
        t.push_str(&format!(
            "[symbols of {} more files left out to fit]\n",
            with.len() - shown
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(n: usize) -> Vec<String> {
        let mut v: Vec<String> = vec!["Cargo.toml".into(), "README.md".into()];
        for d in 0..n {
            for f in 0..15 {
                v.push(format!("crates/c{d:02}/src/file_{f:02}.rs"));
            }
        }
        v.sort();
        v
    }

    #[test]
    fn small_repo_lists_files_with_more_marker() {
        let m = render("proj", Some("abc1234"), &paths(2), 9_000);
        assert_eq!(m.level, 0);
        assert!(m
            .text
            .starts_with("[rma repo map: proj, 32 files, 0B, HEAD abc1234; file lists"));
        assert!(m.text.contains("key files: Cargo.toml README.md"));
        assert!(m.text.contains("crates/c00/src/ file_00.rs"));
        assert!(m.text.contains("+3 more"));
        assert!(m.text.contains("types: rs 30, md 1, toml 1"));
    }

    #[test]
    fn detail_degrades_to_fit_and_never_exceeds_limit() {
        let p = paths(200);
        let m = render("big", None, &p, 9_000);
        assert!(m.level >= 1, "level {}", m.level);
        assert!(m.text.len() <= 9_000);
        for limit in [300, 800, 2_000] {
            let m = render("big", None, &p, limit);
            assert!(m.text.len() <= limit, "{limit}: {}", m.text.len());
        }
    }

    #[test]
    fn deterministic() {
        let p = paths(5);
        assert_eq!(render("x", None, &p, 4_000), render("x", None, &p, 4_000));
    }

    #[test]
    fn real_git_repo_excludes_ignored() {
        let d = tempfile::tempdir().unwrap();
        let g = |a: &[&str]| {
            assert!(Command::new("git")
                .args(a)
                .current_dir(d.path())
                .output()
                .unwrap()
                .status
                .success())
        };
        g(&["init", "-q"]);
        std::fs::write(d.path().join(".gitignore"), "target/\n").unwrap();
        std::fs::create_dir_all(d.path().join("target")).unwrap();
        std::fs::write(d.path().join("target/junk.o"), "x").unwrap();
        std::fs::create_dir_all(d.path().join("src")).unwrap();
        std::fs::write(d.path().join("src/main.rs"), "fn main() {}").unwrap();
        let m = build(d.path(), 9_000).unwrap();
        assert!(m.text.contains("src/ [12B] main.rs"), "{}", m.text);
        assert!(!m.text.contains("junk.o"));
        assert_eq!(m.files, 2); // .gitignore + src/main.rs
    }

    #[test]
    fn map_shows_sizes_entry_points_tests_and_symbols() {
        let d = tempfile::tempdir().unwrap();
        assert!(Command::new("git")
            .args(["init", "-q"])
            .current_dir(d.path())
            .status()
            .unwrap()
            .success());
        let w = |p: &str, t: &str| {
            let f = d.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        };
        w("src/main.rs", "fn main() {}\n");
        w(
            "src/lib.rs",
            &format!(
                "pub fn parse() {{}}\npub struct Ast;\n#[cfg(test)]\nmod t {{}}\n// {}\n",
                "x".repeat(20_000)
            ),
        );
        w("tests/it.rs", "pub fn helper() {}\n");
        w("cmd/tool/main.go", "package main\nfunc main() {}\n");
        let m = build(d.path(), 9_000).unwrap();
        let t = &m.text;
        assert!(
            t.contains("entry points: cmd/tool/main.go src/main.rs"),
            "{t}"
        );
        assert!(
            t.contains("tests: tests/ (1), inline #[cfg(test)] in 1 .rs files"),
            "{t}"
        );
        assert!(t.contains("lib.rs[20K]"), "{t}");
        assert!(t.contains("src/lib.rs: parse Ast"), "{t}");
        assert!(!t.contains("helper"), "test files have no symbols listed");
        // Symbols are dropped first when room is short; the limit always holds.
        let small = build(d.path(), 700).unwrap();
        assert!(small.text.len() <= 700, "{}", small.text.len());
    }

    #[test]
    fn shared_map_is_reused_until_the_file_set_changes() {
        let d = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        assert!(Command::new("git")
            .args(["init", "-q"])
            .current_dir(d.path())
            .status()
            .unwrap()
            .success());
        std::fs::write(d.path().join("a.rs"), "x").unwrap();
        let (m1, cached) = build_shared(d.path(), 9_000, cache.path()).unwrap();
        assert!(!cached);
        let (m2, cached) = build_shared(d.path(), 9_000, cache.path()).unwrap();
        assert!(cached, "same repo state: served from the shared cache");
        assert_eq!(m1, m2);
        // Editing a file doesn't change the map, but a new file must.
        std::fs::write(d.path().join("b.rs"), "y").unwrap();
        let (m3, cached) = build_shared(d.path(), 9_000, cache.path()).unwrap();
        assert!(!cached);
        assert!(m3.text.contains("b.rs"));
        assert_eq!(m3, build(d.path(), 9_000).unwrap());
    }

    #[test]
    fn api_maps_are_cached_until_the_sources_change() {
        let t = tempfile::tempdir().unwrap();
        let cache = t.path().join("maps");
        let lib = t.path().join("dep");
        std::fs::create_dir_all(lib.join("src")).unwrap();
        let f = lib.join("src/lib.rs");
        std::fs::write(&f, "pub fn one() {}\n").unwrap();
        // Outside git: keyed by the sources' contents.
        assert!(!api_shared(&lib, 9_000, &cache).unwrap().1);
        let (m, hit) = api_shared(&lib, 9_000, &cache).unwrap();
        assert!(hit && m.text.contains("pub fn one()"));
        std::fs::write(&f, "pub fn two() {}\n").unwrap();
        let (m, hit) = api_shared(&lib, 9_000, &cache).unwrap();
        assert!(!hit && m.text.contains("pub fn two()"));
        // In git: a second edit of an already-modified file still changes the key.
        let ok = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&lib)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        assert!(!api_shared(&lib, 9_000, &cache).unwrap().1);
        assert!(api_shared(&lib, 9_000, &cache).unwrap().1);
        std::fs::write(&f, "pub fn three() {}\n").unwrap();
        let (m, hit) = api_shared(&lib, 9_000, &cache).unwrap();
        assert!(!hit && m.text.contains("pub fn three()"));
    }

    #[test]
    fn a_dependent_repo_gets_its_dependencys_api_map() {
        let t = tempfile::tempdir().unwrap();
        let cache = t.path().join("maps");
        let (a, b) = (t.path().join("liba"), t.path().join("app"));
        for d in [&a, &b] {
            std::fs::create_dir_all(d.join("src")).unwrap();
            assert!(Command::new("git")
                .args(["init", "-q"])
                .current_dir(d)
                .status()
                .unwrap()
                .success());
        }
        std::fs::write(a.join("src/lib.rs"), "pub fn parse(s: &str) -> Ast {\n}\n").unwrap();
        std::fs::write(
            b.join("Cargo.toml"),
            "[package]\nname = \"app\"\n[dependencies]\nliba = { path = \"../liba\" }\n",
        )
        .unwrap();
        let list = deps_map(&b, &[], None, 9_000, &cache).unwrap();
        assert!(
            list.contains("liba") && list.contains("Cargo path dep (Cargo.toml)"),
            "{list}"
        );
        let api = deps_map(&b, &[], Some("liba"), 9_000, &cache).unwrap();
        assert!(
            api.contains("src/lib.rs\n  1: pub fn parse(s: &str) -> Ast"),
            "{api}"
        );
        // Another session, in another dependent repo, gets the same cached map.
        let c = t.path().join("tool");
        std::fs::create_dir_all(&c).unwrap();
        assert!(Command::new("git")
            .args(["init", "-q"])
            .current_dir(&c)
            .status()
            .unwrap()
            .success());
        let (_, hit) = api_shared(&a.canonicalize().unwrap(), 9_000, &cache).unwrap();
        assert!(hit);
        assert!(
            deps_map(&c, &[], Some("liba"), 9_000, &cache).is_err(),
            "not related to tool"
        );
        assert!(deps_map(&c, &["../liba".into()], Some("liba"), 9_000, &cache).is_ok());
    }

    #[test]
    fn work_state_names_branch_and_changes() {
        let clean = b"# branch.oid abc\0# branch.head main\0";
        assert_eq!(describe_state(clean), "on main, working tree clean");
        let dirty =
            b"# branch.head dev\x001 .M N... 100644 100644 100644 a b src/x.rs\0? new.txt\0";
        assert_eq!(
            describe_state(dirty),
            "on dev, 2 changed or untracked: src/x.rs new.txt"
        );
    }
}
