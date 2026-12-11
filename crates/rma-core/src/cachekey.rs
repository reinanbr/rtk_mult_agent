//! Cache key for a read-only command, computed **where the command runs** (inside
//! `rma exec`, in the agent's shell, with its real `$PWD`), immediately before and again
//! after running it. A result is stored only if both keys match.
//!
//! Key = BLAKE3 over, in order:
//! 1. key format version;
//! 2. the full argv (after RTK's rewrite, after shell expansion);
//! 3. canonical cwd;
//! 4. selected environment variables (locale, colour, `GIT_*`, `RTK_*`, `TZ`, `COLUMNS`);
//! 5. stat of the executable (an upgraded `rtk`/`git` changes output) and of RTK's config files;
//! 6. repo toplevel and `git status --porcelain=v2 --branch --untracked-files=all` (HEAD oid,
//!    branch, upstream and ahead/behind, every modified/staged/untracked/unmerged path);
//! 7. stat (size, mtime, ctime, inode, mode) of every path listed in (6);
//! 8. per input class:
//!    - GitState: all refs (`for-each-ref`) and stat of git config files;
//!    - Files: stat of each argument that exists, a marker for those that don't;
//!    - Listing: stat of every entry of each listed directory;
//!    - Recursive: refuses scopes that contain `.git` or gitignored entries, then stat of
//!      every directory under the scope (catches empty dirs, renames, deletions).
//!
//! Any failure (not a git repo, too many dirty paths, ignored files in scope, git error)
//! returns [`KeyError`] and the command runs uncached. Known blind spots are listed in
//! docs/ARCHITECTURE.md §4 (e.g. `git update-index --assume-unchanged` files).

use crate::cmdline::InputClass;
use crate::config::KeyMode;
use std::fmt::Write as _;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const KEY_VERSION: &str = "rma-key-v1";
const MAX_LISTING: usize = 5_000;
const MAX_WALK_DIRS: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    NotARepo,
    Git(String),
    TooManyDirtyPaths(usize),
    IgnoredInScope(String),
    ScopeContainsGitDir(String),
    ScopeOutsideRepo(String),
    TooLarge(&'static str),
    Io(String),
}

impl std::fmt::Display for KeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotARepo => write!(f, "not inside a git repository"),
            Self::Git(e) => write!(f, "git failed: {e}"),
            Self::TooManyDirtyPaths(n) => write!(f, "{n} modified/untracked paths"),
            Self::IgnoredInScope(p) => write!(f, "gitignored files under {p}"),
            Self::ScopeContainsGitDir(p) => write!(f, "{p} contains the .git directory"),
            Self::ScopeOutsideRepo(p) => write!(f, "{p} is outside the repository"),
            Self::TooLarge(what) => write!(f, "too many {what}"),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKey {
    /// Hex BLAKE3 digest.
    pub digest: String,
    pub repo_root: PathBuf,
}

pub struct KeyInput<'a> {
    pub argv: &'a [String],
    pub cwd: &'a Path,
    pub class: InputClass,
    pub max_dirty_paths: usize,
    pub mode: KeyMode,
}

/// Programs whose output depends only on file contents and their arguments (no mtimes,
/// inodes, sizes on disk or absolute paths): the only ones keyed by content.
const CONTENT_PROGRAMS: &[&str] = &[
    "git", "rg", "grep", "egrep", "fgrep", "cat", "head", "tail", "wc", "sed", "read", "diff",
    "cmp", "jq", "nl", "cut", "sort", "uniq",
];
const CONTENT_KEY_VERSION: &str = "rma-key-content-v1";
/// Content mode hashes modified files; past this many bytes it gives up (no caching).
const MAX_CONTENT_BYTES: u64 = 64 * 1024 * 1024;

/// Whether `compute` can key this command by content (see [`KeyMode::Content`]).
fn content_eligible(input: &KeyInput) -> bool {
    let seg = crate::cmdline::Segment {
        words: input.argv.to_vec(),
        ..Default::default()
    };
    let logical = crate::cmdline::logical_argv(&seg);
    let Some(prog) = logical.first().map(|c| crate::cmdline::basename(c)) else {
        return false;
    };
    let relative = |a: &String| {
        !a.starts_with('/')
            && !a.starts_with('~')
            && !Path::new(a)
                .components()
                .any(|c| c == std::path::Component::ParentDir)
    };
    input.mode == KeyMode::Content
        && CONTENT_PROGRAMS.contains(&prog)
        && matches!(input.class, InputClass::GitState | InputClass::Files)
        && logical.iter().skip(1).all(relative)
}

const ENV_EXACT: &[&str] = &[
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    "LC_COLLATE",
    "NO_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "FORCE_COLOR",
    "COLUMNS",
    "TERM",
    "TZ",
    "HOME",
    "PATH",
];

fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>, KeyError> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        // Never take the index lock: agents may be running git at the same time.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .map_err(|e| KeyError::Git(e.to_string()))?;
    if !out.status.success() {
        return Err(KeyError::Git(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(out.stdout)
}

pub fn repo_root(cwd: &Path) -> Result<PathBuf, KeyError> {
    let out = git(cwd, &["rev-parse", "--show-toplevel"]).map_err(|_| KeyError::NotARepo)?;
    let s = String::from_utf8_lossy(&out).trim().to_string();
    if s.is_empty() {
        return Err(KeyError::NotARepo);
    }
    Ok(PathBuf::from(s))
}

/// Cheap repo detection without spawning git (hook hot path): nearest ancestor holding
/// a `.git` directory or file (worktrees use a file).
pub fn find_repo_root_fast(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|d| d.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Stat signature of a path: mode, size, mtime, ctime, inode, device (or `missing`).
pub fn stat_sig(path: &Path) -> String {
    match std::fs::symlink_metadata(path) {
        Ok(m) => format!(
            "{}:{}:{}.{}:{}.{}:{}:{}",
            m.mode(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
            m.ino(),
            m.dev()
        ),
        Err(_) => "missing".into(),
    }
}

/// Paths named by a porcelain v2 `-z` status (relative to the repo root), and whether
/// any entry is ignored (`!`).
pub fn parse_porcelain_v2(out: &[u8]) -> (Vec<String>, bool) {
    let mut paths = Vec::new();
    let mut ignored = false;
    let mut items = out.split(|b| *b == 0).filter(|i| !i.is_empty());
    while let Some(item) = items.next() {
        let line = String::from_utf8_lossy(item);
        let take = |n: usize| line.splitn(n, ' ').nth(n - 1).map(str::to_owned);
        match item[0] {
            b'1' => paths.extend(take(9)),
            b'2' => {
                paths.extend(take(10));
                // Renames carry the original path as the next NUL-separated item.
                if let Some(orig) = items.next() {
                    paths.push(String::from_utf8_lossy(orig).into_owned());
                }
            }
            b'u' => paths.extend(take(11)),
            b'?' => paths.extend(take(2)),
            b'!' => {
                ignored = true;
                paths.extend(take(2));
            }
            _ => {} // '#' headers are hashed as part of the raw output
        }
    }
    (paths, ignored)
}

fn which(cmd: &str) -> Option<PathBuf> {
    if cmd.contains('/') {
        return Some(PathBuf::from(cmd));
    }
    std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p)
            .map(|d| d.join(cmd))
            .find(|f| f.is_file())
    })
}

fn rtk_config_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME").filter(|x| !x.is_empty()) {
        v.push(PathBuf::from(x).join("rtk"));
    }
    if let Some(h) = std::env::var_os("HOME") {
        let h = PathBuf::from(h);
        v.push(h.join(".config/rtk"));
        v.push(h.join("Library/Application Support/rtk"));
    }
    v
}

fn listing_sig(dir: &Path, out: &mut String) -> Result<(), KeyError> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| KeyError::Io(format!("{}: {e}", dir.display())))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    if entries.len() > MAX_LISTING {
        return Err(KeyError::TooLarge("directory entries"));
    }
    entries.sort();
    for e in entries {
        let _ = writeln!(out, "L {} {}", e.display(), stat_sig(&e));
    }
    Ok(())
}

fn walk_dirs(scope: &Path, out: &mut String) -> Result<(), KeyError> {
    let mut stack = vec![scope.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        seen += 1;
        if seen > MAX_WALK_DIRS {
            return Err(KeyError::TooLarge("directories"));
        }
        let _ = writeln!(out, "D {} {}", dir.display(), stat_sig(&dir));
        let mut subdirs: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map_err(|e| KeyError::Io(format!("{}: {e}", dir.display())))?
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect();
        subdirs.sort();
        stack.extend(subdirs.into_iter().rev());
    }
    Ok(())
}

/// Arguments that name existing paths, resolved against `cwd`. Flags are skipped.
fn path_args(argv: &[String], cwd: &Path) -> Vec<(String, PathBuf)> {
    argv.iter()
        .skip(1)
        .filter(|a| !a.starts_with('-'))
        .map(|a| (a.clone(), cwd.join(a)))
        .collect()
}

pub fn compute(input: &KeyInput) -> Result<CacheKey, KeyError> {
    if content_eligible(input) {
        return compute_content(input);
    }
    compute_path(input)
}

/// Content of a path for content keys: type, permission bits and a BLAKE3 of the bytes
/// (or the link target). `budget` limits the total bytes hashed.
fn content_sig(p: &Path, budget: &mut u64) -> Result<String, KeyError> {
    let m = match std::fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(_) => return Ok("missing".into()),
    };
    let ft = m.file_type();
    if ft.is_symlink() {
        let t = std::fs::read_link(p).map_err(|e| KeyError::Io(e.to_string()))?;
        return Ok(format!("l {}", t.display()));
    }
    if ft.is_dir() {
        return Ok(format!("d {:o}", m.mode() & 0o7777));
    }
    if !ft.is_file() {
        return Err(KeyError::Io(format!(
            "{} is not a regular file",
            p.display()
        )));
    }
    *budget = budget
        .checked_sub(m.len())
        .ok_or(KeyError::TooLarge("bytes in modified files"))?;
    let bytes = std::fs::read(p).map_err(|e| KeyError::Io(e.to_string()))?;
    Ok(format!(
        "f {:o} {}",
        m.mode() & 0o7777,
        blake3::hash(&bytes).to_hex()
    ))
}

/// Content key (see [`KeyMode::Content`]): no absolute path, no stat data from the repo.
fn compute_content(input: &KeyInput) -> Result<CacheKey, KeyError> {
    let cwd = input
        .cwd
        .canonicalize()
        .map_err(|e| KeyError::Io(e.to_string()))?;
    let root = repo_root(&cwd)?;
    let root = root.canonicalize().unwrap_or(root);
    let rel_cwd = cwd.strip_prefix(&root).unwrap_or(Path::new("?outside"));
    let seg = crate::cmdline::Segment {
        words: input.argv.to_vec(),
        ..Default::default()
    };
    let is_git = crate::cmdline::logical_argv(&seg)
        .first()
        .is_some_and(|c| crate::cmdline::basename(c) == "git");
    let mut s = String::with_capacity(4096);
    let _ = writeln!(s, "{CONTENT_KEY_VERSION}");
    for a in input.argv {
        let _ = writeln!(s, "A {a}");
    }
    let _ = writeln!(s, "c {}", rel_cwd.display());
    common_env_and_tools(input, &mut s)?;

    let status = git(
        &root,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--untracked-files=all",
        ],
    )?;
    let (dirty, _) = parse_porcelain_v2(&status);
    if dirty.len() > input.max_dirty_paths {
        return Err(KeyError::TooManyDirtyPaths(dirty.len()));
    }
    // HEAD and every changed entry (index object names, modes, paths). The branch name
    // and upstream only matter to git's own output.
    for item in status.split(|b| *b == 0).filter(|i| !i.is_empty()) {
        let line = String::from_utf8_lossy(item);
        let keep = !line.starts_with("# branch.") || line.starts_with("# branch.oid") || is_git;
        if keep {
            let _ = writeln!(s, "S {line}");
        }
    }
    let mut budget = MAX_CONTENT_BYTES;
    for p in &dirty {
        let _ = writeln!(s, "P {p} {}", content_sig(&root.join(p), &mut budget)?);
    }

    match input.class {
        InputClass::GitState => {
            if is_git {
                let refs = git(
                    &root,
                    &["for-each-ref", "--format=%(objectname) %(refname)"],
                )?;
                let _ = writeln!(s, "F {}", blake3::hash(&refs).to_hex());
                let common = git(&root, &["rev-parse", "--git-common-dir"])?;
                let common = root.join(String::from_utf8_lossy(&common).trim());
                let home = std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_default();
                for (name, cfg) in [
                    ("repo", common.join("config")),
                    ("global", home.join(".gitconfig")),
                    ("xdg", home.join(".config/git/config")),
                    ("ignore", home.join(".config/git/ignore")),
                ] {
                    let _ = writeln!(s, "G {name} {}", content_sig(&cfg, &mut budget)?);
                }
            }
            check_not_ignored(&root, input.argv, &cwd)?;
        }
        InputClass::Files => {
            for (arg, p) in path_args(input.argv, &cwd) {
                if p.is_dir() {
                    return Err(KeyError::Io(format!("{arg} is a directory")));
                }
                let _ = writeln!(s, "f {arg} {}", content_sig(&p, &mut budget)?);
            }
        }
        _ => unreachable!("content_eligible admits GitState and Files only"),
    }
    Ok(CacheKey {
        digest: blake3::hash(s.as_bytes()).to_hex().to_string(),
        repo_root: root,
    })
}

/// Environment, executable and RTK config lines shared by both key modes.
fn common_env_and_tools(input: &KeyInput, s: &mut String) -> Result<(), KeyError> {
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| {
            ENV_EXACT.contains(&k.as_str()) || k.starts_with("GIT_") || k.starts_with("RTK_")
        })
        .collect();
    env.sort();
    for (k, v) in env {
        let _ = writeln!(s, "E {k}={v}");
    }
    if let Some(bin) = input.argv.first().and_then(|c| which(c)) {
        let _ = writeln!(s, "B {} {}", bin.display(), stat_sig(&bin));
    }
    for dir in rtk_config_dirs() {
        if dir.is_dir() {
            listing_sig(&dir, s)?;
        }
    }
    Ok(())
}

fn compute_path(input: &KeyInput) -> Result<CacheKey, KeyError> {
    let cwd = input
        .cwd
        .canonicalize()
        .map_err(|e| KeyError::Io(e.to_string()))?;
    let root = repo_root(&cwd)?;
    let root = root.canonicalize().unwrap_or(root);
    let mut s = String::with_capacity(4096);

    let _ = writeln!(s, "{KEY_VERSION}");
    for a in input.argv {
        let _ = writeln!(s, "A {a}");
    }
    let _ = writeln!(s, "C {}", cwd.display());
    let _ = writeln!(s, "R {}", root.display());
    common_env_and_tools(input, &mut s)?;

    let status = git(
        &root,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--untracked-files=all",
        ],
    )?;
    let (dirty, _) = parse_porcelain_v2(&status);
    if dirty.len() > input.max_dirty_paths {
        return Err(KeyError::TooManyDirtyPaths(dirty.len()));
    }
    s.push_str("S ");
    s.push_str(&blake3::hash(&status).to_hex());
    s.push('\n');
    for p in &dirty {
        let _ = writeln!(s, "P {p} {}", stat_sig(&root.join(p)));
    }

    match input.class {
        InputClass::GitState => {
            let refs = git(
                &root,
                &["for-each-ref", "--format=%(objectname) %(refname)"],
            )?;
            let _ = writeln!(s, "F {}", blake3::hash(&refs).to_hex());
            let git_dir = git(&root, &["rev-parse", "--absolute-git-dir"])?;
            let git_dir = PathBuf::from(String::from_utf8_lossy(&git_dir).trim());
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default();
            for cfg in [
                git_dir.join("config"),
                home.join(".gitconfig"),
                home.join(".config/git/config"),
                home.join(".config/git/ignore"),
            ] {
                let _ = writeln!(s, "G {} {}", cfg.display(), stat_sig(&cfg));
            }
            // Explicit ignored paths (e.g. `rg foo target/`) bypass the ignore rules.
            check_not_ignored(&root, input.argv, &cwd)?;
        }
        InputClass::Files => {
            for (arg, p) in path_args(input.argv, &cwd) {
                if p.is_dir() {
                    return Err(KeyError::Io(format!("{arg} is a directory")));
                }
                let _ = writeln!(s, "f {arg} {}", stat_sig(&p));
            }
        }
        InputClass::Listing => {
            let dirs: Vec<_> = path_args(input.argv, &cwd)
                .into_iter()
                .filter(|(_, p)| p.exists())
                .collect();
            if dirs.is_empty() {
                listing_sig(&cwd, &mut s)?;
            }
            for (arg, p) in dirs {
                let _ = writeln!(s, "l {arg} {}", stat_sig(&p));
                if p.is_dir() {
                    listing_sig(&p, &mut s)?;
                }
            }
        }
        InputClass::Recursive => {
            let mut scopes: Vec<PathBuf> = path_args(input.argv, &cwd)
                .into_iter()
                .filter(|(_, p)| p.is_dir())
                .map(|(_, p)| p)
                .collect();
            if scopes.is_empty() {
                scopes.push(cwd.clone());
            }
            for (arg, p) in path_args(input.argv, &cwd) {
                if !p.is_dir() {
                    let _ = writeln!(s, "f {arg} {}", stat_sig(&p));
                }
            }
            for scope in scopes {
                let scope = scope
                    .canonicalize()
                    .map_err(|e| KeyError::Io(e.to_string()))?;
                if !scope.starts_with(&root) {
                    return Err(KeyError::ScopeOutsideRepo(scope.display().to_string()));
                }
                if scope == root || root.starts_with(&scope) {
                    return Err(KeyError::ScopeContainsGitDir(scope.display().to_string()));
                }
                let rel = scope.strip_prefix(&root).unwrap_or(&scope);
                let ignored = git(
                    &root,
                    &[
                        "status",
                        "--porcelain=v2",
                        "-z",
                        "--ignored=matching",
                        "--untracked-files=normal",
                        "--",
                        &rel.display().to_string(),
                    ],
                )?;
                if parse_porcelain_v2(&ignored).1 {
                    return Err(KeyError::IgnoredInScope(rel.display().to_string()));
                }
                walk_dirs(&scope, &mut s)?;
            }
        }
    }

    Ok(CacheKey {
        digest: blake3::hash(s.as_bytes()).to_hex().to_string(),
        repo_root: root,
    })
}

fn check_not_ignored(root: &Path, argv: &[String], cwd: &Path) -> Result<(), KeyError> {
    let paths: Vec<String> = path_args(argv, cwd)
        .into_iter()
        .filter(|(_, p)| p.exists())
        .map(|(_, p)| p.display().to_string())
        .collect();
    if paths.is_empty() {
        return Ok(());
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["check-ignore", "--"])
        .args(&paths)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .map_err(|e| KeyError::Git(e.to_string()))?;
    // Exit 0 = at least one path is ignored; 1 = none; other = error.
    match out.status.code() {
        Some(1) => Ok(()),
        Some(0) => Err(KeyError::IgnoredInScope(
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
        )),
        _ => Err(KeyError::Git(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Repo(tempfile::TempDir);

    impl Repo {
        fn new() -> Self {
            let d = tempfile::tempdir().unwrap();
            let r = Self(d);
            r.git(&["init", "-q", "-b", "main"]);
            r.write("a.txt", "a\n");
            r.write("src/lib.rs", "fn x() {}\n");
            r.write(".gitignore", "target/\n");
            r.git(&["add", "."]);
            r.git(&[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-qm",
                "init",
            ]);
            r
        }
        fn path(&self) -> PathBuf {
            self.0.path().canonicalize().unwrap()
        }
        fn git(&self, args: &[&str]) {
            let ok = Command::new("git")
                .arg("-C")
                .arg(self.0.path())
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        }
        fn write(&self, rel: &str, content: &str) {
            let p = self.0.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        }
        fn key(&self, line: &str, cwd_rel: &str) -> Result<String, KeyError> {
            let argv: Vec<String> = crate::cmdline::parse(line).segments[0].words.clone();
            let class = crate::cmdline::cacheable(
                crate::cmdline::logical_argv(&crate::cmdline::Segment {
                    words: argv.clone(),
                    ..Default::default()
                }),
                &crate::config::CacheConfig::default().allow,
            )
            .expect("cacheable");
            compute(&KeyInput {
                argv: &argv,
                cwd: &self.path().join(cwd_rel),
                class,
                max_dirty_paths: 100,
                mode: KeyMode::Path,
            })
            .map(|k| k.digest)
        }
    }

    /// mtime granularity can be coarse; make sure a rewrite is observable.
    fn tick() {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    #[test]
    fn stable_when_nothing_changes() {
        let r = Repo::new();
        assert_eq!(
            r.key("git status", "").unwrap(),
            r.key("git status", "").unwrap()
        );
        assert_eq!(
            r.key("cat a.txt", "").unwrap(),
            r.key("cat a.txt", "").unwrap()
        );
    }

    #[test]
    fn identical_argv_in_different_cwd_differs() {
        let r = Repo::new();
        assert_ne!(
            r.key("git status", "").unwrap(),
            r.key("git status", "src").unwrap()
        );
        assert_ne!(r.key("ls", "").unwrap(), r.key("ls", "src").unwrap());
    }

    #[test]
    fn editing_a_tracked_file_changes_the_key_even_when_already_dirty() {
        let r = Repo::new();
        let k0 = r.key("git diff", "").unwrap();
        tick();
        r.write("a.txt", "b\n");
        let k1 = r.key("git diff", "").unwrap();
        assert_ne!(k0, k1);
        // Second edit of an already-modified file: porcelain is identical, stat is not.
        tick();
        r.write("a.txt", "c\n");
        assert_ne!(k1, r.key("git diff", "").unwrap());
    }

    #[test]
    fn untracked_files_change_the_key() {
        let r = Repo::new();
        let k0 = r.key("rg fn", "").unwrap();
        r.write("src/new.rs", "fn y() {}\n");
        let k1 = r.key("rg fn", "").unwrap();
        assert_ne!(k0, k1);
        tick();
        r.write("src/new.rs", "fn z() {}\n");
        assert_ne!(k1, r.key("rg fn", "").unwrap());
    }

    #[test]
    fn branch_switch_and_new_commit_change_the_key() {
        let r = Repo::new();
        let k0 = r.key("git log", "").unwrap();
        r.git(&["checkout", "-q", "-b", "feature"]);
        let k1 = r.key("git log", "").unwrap();
        assert_ne!(k0, k1, "branch name is part of the key");
        r.write("b.txt", "b\n");
        r.git(&["add", "b.txt"]);
        r.git(&[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-qm",
            "b",
        ]);
        let k2 = r.key("git log", "").unwrap();
        assert_ne!(k1, k2);
        r.git(&["checkout", "-q", "main"]);
        let k3 = r.key("git log", "").unwrap();
        assert_ne!(k2, k3, "switching back changes HEAD");
        assert_ne!(k0, k3, "a new branch ref exists since k0");
    }

    #[test]
    fn new_ref_changes_git_key() {
        let r = Repo::new();
        let k0 = r.key("git log", "").unwrap();
        r.git(&["tag", "v1"]);
        assert_ne!(k0, r.key("git log", "").unwrap());
    }

    #[test]
    fn explicit_ignored_file_is_keyed_by_stat() {
        let r = Repo::new();
        r.write("target/out.txt", "1\n");
        let k0 = r.key("cat target/out.txt", "").unwrap();
        tick();
        r.write("target/out.txt", "2\n");
        assert_ne!(k0, r.key("cat target/out.txt", "").unwrap());
    }

    #[test]
    fn recursive_scope_rules() {
        let r = Repo::new();
        // Repo root contains .git: refused.
        assert!(matches!(
            r.key("grep -r fn .", ""),
            Err(KeyError::ScopeContainsGitDir(_))
        ));
        // Subdirectory without ignored files: allowed, and new empty dirs are seen.
        let k0 = r.key("find src", "").unwrap();
        std::fs::create_dir(r.path().join("src/empty")).unwrap();
        assert_ne!(k0, r.key("find src", "").unwrap());
        // Ignored files in scope: refused.
        r.write("src/target/x.o", "bin");
        assert!(matches!(
            r.key("find src", ""),
            Err(KeyError::IgnoredInScope(_))
        ));
    }

    #[test]
    fn rg_on_explicit_ignored_path_is_refused() {
        let r = Repo::new();
        r.write("target/x.txt", "fn\n");
        assert!(matches!(
            r.key("rg fn target", ""),
            Err(KeyError::IgnoredInScope(_))
        ));
        assert!(r.key("rg fn src", "").is_ok());
    }

    #[test]
    fn listing_sees_ignored_entries() {
        let r = Repo::new();
        let k0 = r.key("ls", "").unwrap();
        std::fs::create_dir_all(r.path().join("target")).unwrap();
        assert_ne!(
            k0,
            r.key("ls", "").unwrap(),
            "new ignored dir is listed by ls"
        );
    }

    #[test]
    fn too_many_dirty_paths_bypasses() {
        let r = Repo::new();
        for i in 0..101 {
            r.write(&format!("u/{i}.txt"), "x");
        }
        assert!(matches!(
            r.key("git status", ""),
            Err(KeyError::TooManyDirtyPaths(101))
        ));
    }

    #[test]
    fn not_a_repo() {
        let d = tempfile::tempdir().unwrap();
        let argv = vec!["ls".to_string()];
        let err = compute(&KeyInput {
            argv: &argv,
            cwd: d.path(),
            class: InputClass::Listing,
            max_dirty_paths: 10,
            mode: KeyMode::Path,
        })
        .unwrap_err();
        assert_eq!(err, KeyError::NotARepo);
    }

    #[test]
    fn porcelain_parser_handles_renames_and_spaces() {
        let raw = b"# branch.oid abc\x001 .M N... 100644 100644 100644 h1 h2 a b.txt\x002 R. N... 100644 100644 100644 h1 h2 R100 new name.txt\x00old name.txt\x00? un tracked\x00! ign\x00";
        let (paths, ignored) = parse_porcelain_v2(raw);
        assert_eq!(
            paths,
            [
                "a b.txt",
                "new name.txt",
                "old name.txt",
                "un tracked",
                "ign"
            ]
        );
        assert!(ignored);
    }

    fn key_at(dir: &Path, line: &str, mode: KeyMode) -> Result<String, KeyError> {
        let argv: Vec<String> = crate::cmdline::parse(line).segments[0].words.clone();
        let seg = crate::cmdline::Segment {
            words: argv.clone(),
            ..Default::default()
        };
        let class = crate::cmdline::cacheable(
            crate::cmdline::logical_argv(&seg),
            &crate::config::CacheConfig::default().allow,
        )
        .expect("cacheable");
        compute(&KeyInput {
            argv: &argv,
            cwd: dir,
            class,
            max_dirty_paths: 100,
            mode,
        })
        .map(|k| k.digest)
    }

    /// Repo `r` plus a detached worktree of the same commit.
    fn worktrees() -> (Repo, PathBuf, tempfile::TempDir) {
        let r = Repo::new();
        let parent = tempfile::tempdir().unwrap();
        let wt = parent.path().join("wt");
        r.git(&["worktree", "add", "-q", "--detach", wt.to_str().unwrap()]);
        r.git(&["checkout", "-q", "--detach"]);
        (r, wt.canonicalize().unwrap(), parent)
    }

    #[test]
    fn content_mode_shares_between_identical_worktrees() {
        let (r, wt, _keep) = worktrees();
        let c = KeyMode::Content;
        for line in [
            "rtk rg -n fn",
            "cat a.txt",
            "rtk git status",
            "git log --oneline",
        ] {
            assert_eq!(
                key_at(&r.path(), line, c).unwrap(),
                key_at(&wt, line, c).unwrap(),
                "{line}"
            );
            assert_ne!(
                key_at(&r.path(), line, KeyMode::Path).unwrap(),
                key_at(&wt, line, KeyMode::Path).unwrap(),
                "path mode never shares: {line}"
            );
        }
        // Same subdirectory, same key; different subdirectory, different key.
        assert_eq!(
            key_at(&r.path().join("src"), "rg fn", c).unwrap(),
            key_at(&wt.join("src"), "rg fn", c).unwrap()
        );
        assert_ne!(
            key_at(&r.path(), "rg fn", c).unwrap(),
            key_at(&r.path().join("src"), "rg fn", c).unwrap()
        );
    }

    #[test]
    fn content_mode_follows_contents_not_mtimes() {
        let (r, wt, _keep) = worktrees();
        let c = KeyMode::Content;
        let same =
            |line: &str| key_at(&r.path(), line, c).unwrap() == key_at(&wt, line, c).unwrap();
        std::fs::write(wt.join("a.txt"), "changed\n").unwrap();
        assert!(!same("cat a.txt"));
        assert!(
            !same("rg changed"),
            "a modified tracked file changes rg's key"
        );
        tick();
        r.write("a.txt", "changed\n");
        assert!(
            same("cat a.txt"),
            "same bytes, different mtime and inode: shared"
        );
        assert!(same("rg changed"));
        std::fs::write(wt.join("new.rs"), "x").unwrap();
        assert!(!same("rg x"), "untracked file contents count");
        r.write("new.rs", "x");
        assert!(same("rg x"));
    }

    #[test]
    fn content_mode_keeps_metadata_and_absolute_commands_path_keyed() {
        let (r, wt, _keep) = worktrees();
        let c = KeyMode::Content;
        let differ =
            |line: &str| key_at(&r.path(), line, c).unwrap() != key_at(&wt, line, c).unwrap();
        assert!(
            differ("ls"),
            "ls prints metadata (with -l) and is path-keyed"
        );
        assert!(differ("wc -l ../x"), "parent-relative argument");
        let abs = format!("cat {}", r.path().join("a.txt").display());
        assert_ne!(
            key_at(&r.path(), &abs, c).unwrap(),
            key_at(&wt, &abs, c).unwrap(),
            "absolute argument: path mode"
        );
    }

    #[test]
    fn content_mode_git_output_depends_on_branch() {
        let (r, wt, _keep) = worktrees();
        r.git(&["checkout", "-q", "-b", "feature"]);
        let c = KeyMode::Content;
        assert_ne!(
            key_at(&r.path(), "git status", c).unwrap(),
            key_at(&wt, "git status", c).unwrap(),
            "git status prints the branch"
        );
        assert_eq!(
            key_at(&r.path(), "rg fn", c).unwrap(),
            key_at(&wt, "rg fn", c).unwrap(),
            "rg doesn't"
        );
    }
}
