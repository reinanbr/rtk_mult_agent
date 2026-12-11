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
        .filter(|h| !h.is_empty());
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".into());
    Ok(render(&name, head.as_deref(), &paths, max_chars))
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
    h.update(b"rma-map-v2\0");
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
        // The API map reads file contents: modified files must change the key, and the
        // status line of an already-modified file doesn't change when it is edited again.
        if kind == "api" {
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
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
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

fn header(name: &str, head: Option<&str>, paths: &[String], level: u8) -> String {
    let detail = ["file lists", "per-directory counts", "top-level counts"][level as usize];
    let mut h = format!(
        "[rma repo map: {name}, {} files{}; {detail}; ignored files excluded. \
         Use it to pick files to read instead of listing directories.]\n",
        paths.len(),
        head.map(|h| format!(", HEAD {h}")).unwrap_or_default()
    );
    h.push_str(&format!("types: {}\n", ext_summary(paths)));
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
    h
}

fn by_dir(paths: &[String], depth: Option<usize>) -> BTreeMap<String, Vec<&str>> {
    let mut m: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for p in paths {
        let (dir, file) = split(p);
        let dir = match depth {
            Some(d) => dir.split('/').take(d).collect::<Vec<_>>().join("/"),
            None => dir.to_string(),
        };
        m.entry(dir).or_default().push(file);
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

/// Pure rendering (tested without git).
pub fn render(name: &str, head: Option<&str>, paths: &[String], max_chars: usize) -> RepoMap {
    let attempts: [(u8, Option<usize>); 4] = [(0, None), (1, None), (2, Some(2)), (2, Some(1))];
    let mut last = String::new();
    for (level, depth) in attempts {
        let mut t = header(name, head, paths, level);
        for (dir, files) in by_dir(paths, depth) {
            if level == 0 {
                let shown: Vec<&str> = files.iter().take(PER_DIR).copied().collect();
                let more = files.len().saturating_sub(PER_DIR);
                t.push_str(&format!("{} {}", dir_label(&dir), shown.join(" ")));
                if more > 0 {
                    t.push_str(&format!(" +{more} more"));
                }
                t.push('\n');
            } else {
                t.push_str(&format!("{} ({})\n", dir_label(&dir), files.len()));
            }
        }
        if t.len() <= max_chars {
            return RepoMap {
                text: t,
                files: paths.len(),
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
        files: paths.len(),
        level: 2,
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
            .starts_with("[rma repo map: proj, 32 files, HEAD abc1234; file lists"));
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
        assert!(m.text.contains("src/ main.rs"), "{}", m.text);
        assert!(!m.text.contains("junk.o"));
        assert_eq!(m.files, 2); // .gitignore + src/main.rs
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
}
