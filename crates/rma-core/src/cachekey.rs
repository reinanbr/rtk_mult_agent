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
//!      every directory under the scope (catches empty dirs, renames, deletions);
//!    - Build (test runners, linters, type checkers): build-related environment
//!      variables, stat of dependency-install markers (`node_modules/.package-lock.json`,
//!      `.venv/pyvenv.cfg`, …), `.env*` files and toolchain binaries.
//!
//! Any failure (not a git repo, too many dirty paths, ignored files in scope, git error)
//! returns [`KeyError`] and the command runs uncached. Known blind spots are listed in
//! docs/ARCHITECTURE.md §4 (e.g. `git update-index --assume-unchanged` files).

use crate::cmdline::InputClass;
use crate::config::KeyMode;
use std::fmt::Write as _;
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
    /// Dependency stores (M7); `None` = off.
    pub deps: Option<&'a DepStores>,
}

/// Where dependency sources live (see [`crate::config::DepsConfig`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DepStores {
    /// Canonical store roots that exist.
    pub roots: Vec<PathBuf>,
    pub vendor_dirs: Vec<String>,
}

/// Pseudo repo for dependency entries: no writer window or epoch ever applies to it (their
/// key is checked against the files' content at every lookup and after every run).
pub const DEPS_REPO: &str = "rma:deps";

impl DepStores {
    pub fn detect(cfg: &crate::config::DepsConfig) -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let env = |k: &str| {
            std::env::var_os(k)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let mut c: Vec<PathBuf> = Vec::new();
        let cargo = env("CARGO_HOME").or_else(|| home.as_ref().map(|h| h.join(".cargo")));
        if let Some(cargo) = cargo {
            c.push(cargo.join("registry/src"));
            c.push(cargo.join("git/checkouts"));
        }
        let gopath_mod =
            env("GOPATH").and_then(|g| std::env::split_paths(&g).next().map(|p| p.join("pkg/mod")));
        if let Some(m) = env("GOMODCACHE")
            .or(gopath_mod)
            .or_else(|| home.as_ref().map(|h| h.join("go/pkg/mod")))
        {
            c.push(m);
        }
        if let Some(h) = &home {
            c.push(h.join(".local/share/pnpm/store"));
            c.push(h.join("Library/pnpm/store"));
        }
        for s in &cfg.stores {
            let p = match (s.strip_prefix("~/"), &home) {
                (Some(rest), Some(h)) => h.join(rest),
                _ => PathBuf::from(s),
            };
            if p.is_absolute() {
                c.push(p);
            }
        }
        let mut roots: Vec<PathBuf> = c
            .into_iter()
            .filter_map(|p| p.canonicalize().ok())
            .collect();
        roots.sort();
        roots.dedup();
        Self {
            roots,
            vendor_dirs: cfg.vendor_dirs.clone(),
        }
    }

    fn in_store(&self, canonical: &Path) -> bool {
        self.roots.iter().any(|r| canonical.starts_with(r))
    }

    fn in_vendor_dir(&self, arg: &str, canonical: &Path) -> bool {
        let has = |p: &Path| {
            p.components().any(|c| {
                matches!(c, std::path::Component::Normal(n)
                    if self.vendor_dirs.iter().any(|v| n == v.as_str()))
            })
        };
        has(Path::new(arg)) && has(canonical)
    }
}

/// Programs keyed by content inside dependency stores (no `git`: stores aren't repos).
const DEP_PROGRAMS: &[&str] = &[
    "rg", "grep", "egrep", "fgrep", "cat", "head", "tail", "wc", "sed", "read", "diff", "cmp",
    "jq", "nl", "cut", "sort", "uniq",
];
const DEP_KEY_VERSION: &str = "rma-key-dep-v1";
const MAX_DEP_FILES: usize = 20_000;

/// What a dependency key covers: existing path arguments (files or store directories),
/// or the cwd when there are none (`rg foo` run inside a store).
enum DepScope {
    Args(Vec<(String, PathBuf)>),
    Cwd(PathBuf),
}

/// Is this a read of dependency sources only? See [`crate::config::DepsConfig`].
fn dep_scope(input: &KeyInput, stores: &DepStores) -> Option<DepScope> {
    // Unix only for now (see `content_eligible`).
    if cfg!(windows) {
        return None;
    }
    let seg = crate::cmdline::Segment {
        words: input.argv.to_vec(),
        ..Default::default()
    };
    let logical = crate::cmdline::logical_argv(&seg);
    let prog = crate::cmdline::basename(logical.first()?);
    if !DEP_PROGRAMS.contains(&prog) {
        return None;
    }
    let recursive_ok = matches!(input.class, InputClass::GitState | InputClass::Recursive);
    let cwd = input.cwd.canonicalize().ok()?;
    // Arguments naming something that exists are paths; the rest (patterns, flag values)
    // are covered by argv alone.
    let mut paths = Vec::new();
    for a in logical.iter().skip(1).filter(|a| !a.starts_with('-')) {
        let p = cwd.join(a);
        let Ok(canon) = p.canonicalize() else {
            continue;
        };
        let ok = if canon.is_dir() {
            recursive_ok && stores.in_store(&canon) && !inside_git_repo(&canon)
        } else {
            stores.in_store(&canon) || stores.in_vendor_dir(a, &canon)
        };
        if !ok {
            return None;
        }
        paths.push((a.clone(), canon));
    }
    if !paths.is_empty() {
        return Some(DepScope::Args(paths));
    }
    // No path argument: only `rg`/`grep -r` searching the cwd, itself inside a store.
    (recursive_ok && matches!(prog, "rg" | "grep" | "egrep" | "fgrep"))
        .then_some(())
        .filter(|_| stores.in_store(&cwd) && !inside_git_repo(&cwd))
        .map(|_| DepScope::Cwd(cwd))
}

fn inside_git_repo(dir: &Path) -> bool {
    dir.ancestors().any(|d| is_git_dir(&d.join(".git")))
}

/// A `.git` that git would take: a file (worktree, submodule) or a directory with HEAD.
/// Codex's sandbox leaves empty `.git` directories in the temporary directory while it
/// runs, which would make every path under it look like a repository.
fn is_git_dir(p: &Path) -> bool {
    p.is_file() || p.join("HEAD").exists()
}

/// Every file under `dir` (sorted, relative path + content), plus the ignore files of
/// `dir`'s ancestors (they change what rg searches).
fn tree_sig(
    dir: &Path,
    s: &mut String,
    budget: &mut u64,
    files: &mut usize,
) -> Result<(), KeyError> {
    for anc in dir.ancestors().skip(1) {
        for name in [".gitignore", ".ignore", ".rgignore"] {
            let f = anc.join(name);
            if f.exists() {
                let _ = writeln!(s, "I {} {}", f.display(), content_sig(&f, budget)?);
            }
        }
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&d)
            .map_err(|e| KeyError::Io(format!("{}: {e}", d.display())))?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .collect();
        entries.sort();
        for e in entries.into_iter().rev() {
            *files += 1;
            if *files > MAX_DEP_FILES {
                return Err(KeyError::TooLarge("files in dependency scope"));
            }
            let rel = e.strip_prefix(dir).unwrap_or(&e).display().to_string();
            let sig = content_sig(&e, budget)?;
            let is_dir = sig.starts_with("d ");
            let _ = writeln!(s, "T {rel} {sig}");
            if is_dir {
                stack.push(e);
            }
        }
    }
    Ok(())
}

/// Pseudo repo for repo-independent entries (no writer window or epoch applies).
pub const EXTERNAL_REPO: &str = "rma:external";
const EXTERNAL_KEY_VERSION: &str = "rma-key-ext-v1";

/// Environment that selects a toolchain, a cluster, a daemon, an account or a registry.
const EXTERNAL_ENV_PREFIXES: &[&str] = &[
    "KUBE",
    "DOCKER_",
    "GH_",
    "GITHUB_",
    "NPM_CONFIG_",
    "npm_config_",
    "CARGO_",
    "RUSTUP_",
    "RUSTC",
    "GO",
    "NODE_",
    "NVM_",
    "VOLTA_",
    "COREPACK_",
    "PYTHON",
    "PYENV_",
    "VIRTUAL_ENV",
    "CONDA_",
    "ASDF_",
    "MISE_",
    "JAVA_HOME",
    "MAVEN_",
    "GRADLE_",
];

/// Files in the cwd and its ancestors that pick a toolchain version or a registry.
const TOOLCHAIN_FILES: &[&str] = &[
    "rust-toolchain",
    "rust-toolchain.toml",
    ".tool-versions",
    ".mise.toml",
    ".nvmrc",
    ".node-version",
    ".python-version",
    ".npmrc",
    ".yarnrc.yml",
    "package.json",
    "go.mod",
    "go.work",
];

/// Repo-independent key (`--version`, `docker ps`, `gh pr list`, …): argv, the binary,
/// selecting environment, the tools' config files and toolchain files around the cwd.
/// For `gh`, also the repo's git config (its remotes decide which GitHub repo is meant).
fn compute_external(input: &KeyInput) -> Result<CacheKey, KeyError> {
    let cwd = input
        .cwd
        .canonicalize()
        .map_err(|e| KeyError::Io(e.to_string()))?;
    let mut s = String::with_capacity(2048);
    let _ = writeln!(s, "{EXTERNAL_KEY_VERSION}");
    for a in input.argv {
        let _ = writeln!(s, "A {a}");
    }
    common_env_and_tools(input, &mut s)?;
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| EXTERNAL_ENV_PREFIXES.iter().any(|p| k.starts_with(p)))
        .collect();
    env.sort();
    for (k, v) in env {
        // Values may be tokens: only their hash enters the key text.
        let _ = writeln!(s, "X {k}={}", blake3::hash(v.as_bytes()).to_hex());
    }
    let mut budget = MAX_CONTENT_BYTES;
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let mut configs: Vec<PathBuf> = [
        ".kube/config",
        ".docker/config.json",
        ".config/gh/hosts.yml",
        ".config/gh/config.yml",
        ".npmrc",
    ]
    .iter()
    .map(|f| home.join(f))
    .collect();
    if let Some(k) = std::env::var_os("KUBECONFIG") {
        configs.extend(std::env::split_paths(&k));
    }
    for f in configs {
        let _ = writeln!(s, "K {} {}", f.display(), content_sig(&f, &mut budget)?);
    }
    for dir in cwd.ancestors() {
        for name in TOOLCHAIN_FILES {
            let f = dir.join(name);
            if f.exists() {
                let _ = writeln!(s, "T {} {}", f.display(), content_sig(&f, &mut budget)?);
            }
        }
    }
    let seg = crate::cmdline::Segment {
        words: input.argv.to_vec(),
        ..Default::default()
    };
    let is_gh = crate::cmdline::logical_argv(&seg)
        .first()
        .is_some_and(|c| crate::cmdline::basename(c) == "gh");
    if is_gh {
        match git(&cwd, &["rev-parse", "--git-common-dir"]) {
            Ok(dir) => {
                let cfg = cwd
                    .join(String::from_utf8_lossy(&dir).trim())
                    .join("config");
                let _ = writeln!(s, "R {}", content_sig(&cfg, &mut budget)?);
            }
            Err(_) => s.push_str("R none\n"),
        }
    }
    Ok(CacheKey {
        digest: blake3::hash(s.as_bytes()).to_hex().to_string(),
        repo_root: PathBuf::from(EXTERNAL_REPO),
    })
}

/// Dependency key: argv, environment, tools, and the content of what is read. No repo
/// state, no cwd unless the search scope is the cwd.
fn compute_dep(input: &KeyInput, scope: DepScope) -> Result<CacheKey, KeyError> {
    let mut s = String::with_capacity(4096);
    let _ = writeln!(s, "{DEP_KEY_VERSION}");
    for a in input.argv {
        let _ = writeln!(s, "A {a}");
    }
    common_env_and_tools(input, &mut s)?;
    let mut budget = MAX_CONTENT_BYTES;
    let mut files = 0usize;
    match scope {
        DepScope::Cwd(cwd) => {
            let _ = writeln!(s, "C {}", cwd.display());
            tree_sig(&cwd, &mut s, &mut budget, &mut files)?;
        }
        DepScope::Args(paths) => {
            for (arg, canon) in paths {
                if canon.is_dir() {
                    let _ = writeln!(s, "D {arg}");
                    tree_sig(&canon, &mut s, &mut budget, &mut files)?;
                } else {
                    let _ = writeln!(s, "f {arg} {}", content_sig(&canon, &mut budget)?);
                }
            }
        }
    }
    Ok(CacheKey {
        digest: blake3::hash(s.as_bytes()).to_hex().to_string(),
        repo_root: PathBuf::from(DEPS_REPO),
    })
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
            && !a.contains('\\')
            && !a.contains(':')
            && !Path::new(a).is_absolute()
            && !Path::new(a)
                .components()
                .any(|c| c == std::path::Component::ParentDir)
    };
    // Unix only for now: on Windows these keys fall back to path keys (safe, no sharing).
    cfg!(unix)
        && input.mode == KeyMode::Content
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
    "RIPGREP_CONFIG_PATH",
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
        .find(|d| is_git_dir(&d.join(".git")))
        .map(Path::to_path_buf)
}

/// Stat signature of a path: mode, size, mtime, ctime, inode, device (or `missing`).
#[cfg(unix)]
pub fn stat_sig(path: &Path) -> String {
    use std::os::unix::fs::MetadataExt;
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

/// Windows: size, modification and creation times, read-only flag (no inode or ctime).
#[cfg(windows)]
pub fn stat_sig(path: &Path) -> String {
    let t = |r: std::io::Result<std::time::SystemTime>| {
        r.ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos())
    };
    match std::fs::symlink_metadata(path) {
        Ok(m) => format!(
            "{}:{}:{}:{}:{}",
            m.is_dir(),
            m.len(),
            t(m.modified()),
            t(m.created()),
            m.permissions().readonly()
        ),
        Err(_) => "missing".into(),
    }
}

/// Permission bits (Unix) or the read-only flag (Windows), for content keys.
fn mode_bits(m: &std::fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        m.mode() & 0o7777
    }
    #[cfg(windows)]
    {
        u32::from(m.permissions().readonly())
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
        std::env::split_paths(&p).find_map(|d| {
            [
                d.join(cmd),
                d.join(format!("{cmd}{}", std::env::consts::EXE_SUFFIX)),
            ]
            .into_iter()
            .find(|f| f.is_file())
        })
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
    if matches!(input.class, InputClass::Version | InputClass::External) {
        return compute_external(input);
    }
    if let Some(scope) = input.deps.and_then(|d| dep_scope(input, d)) {
        return compute_dep(input, scope);
    }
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
        return Ok(format!("d {:o}", mode_bits(&m)));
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
        mode_bits(&m),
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
    // ripgrep's config file changes its output (flags, ignores).
    if let Some(rc) = std::env::var_os("RIPGREP_CONFIG_PATH").filter(|v| !v.is_empty()) {
        let _ = writeln!(s, "Q {}", stat_sig(Path::new(&rc)));
    }
    for dir in rtk_config_dirs() {
        if dir.is_dir() {
            listing_sig(&dir, s)?;
        }
    }
    Ok(())
}

// Git can redirect the checkout even without GIT_WORK_TREE. Defer to it
// for includes, per-worktree config and any possible worktree setting.
fn ordinary_config(dir: &Path) -> bool {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return false;
    };
    let xdg =
        std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from);
    [
        dir.join("config"),
        dir.join("config.worktree"),
        home.join(".gitconfig"),
        xdg.join("git/config"),
        PathBuf::from("/etc/gitconfig"),
        PathBuf::from("/usr/local/etc/gitconfig"),
    ]
    .iter()
    .all(|p| match std::fs::read_to_string(p) {
        Ok(text) => {
            let lower = text.to_ascii_lowercase();
            !lower.contains("worktree") && !lower.contains("include")
        }
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    })
}

/// Whether an environment variable could change which repository git uses. Any `GIT_*`
/// might, but those that only choose programs or prompts: Claude Code sets `GIT_EDITOR`
/// for every command it runs.
fn may_move_git(name: &str) -> bool {
    name.starts_with("GIT_")
        && !matches!(
            name,
            "GIT_PAGER"
                | "GIT_EDITOR"
                | "GIT_SEQUENCE_EDITOR"
                | "GIT_ASKPASS"
                | "GIT_TERMINAL_PROMPT"
        )
}

/// Resolve both config locations in the same Git invocation, including linked worktrees.
fn git_layout(cwd: &Path) -> Result<(PathBuf, PathBuf, PathBuf), KeyError> {
    // Only the ordinary checkout root is unambiguous. Let Git resolve
    // overrides, gitfiles, linked worktrees and paths below the root.
    let dir = cwd.join(".git");
    if cfg!(target_os = "linux")
        && ordinary_config(&dir)
        && dir.symlink_metadata().is_ok_and(|m| m.is_dir())
        && dir.join("HEAD").is_file()
        && dir.join("objects").is_dir()
        && dir.join("refs").is_dir()
        && matches!(dir.join("commondir").try_exists(), Ok(false))
        && !std::env::vars_os().any(|(k, _)| may_move_git(&k.to_string_lossy()))
    {
        return Ok((cwd.to_owned(), dir.clone(), dir));
    }
    let out = git(
        cwd,
        &[
            "rev-parse",
            "--show-toplevel",
            "--absolute-git-dir",
            "--git-common-dir",
        ],
    )?;
    let paths = std::str::from_utf8(&out).map_err(|_| KeyError::NotARepo)?;
    let mut lines = paths.lines();
    let mut next = || {
        lines
            .next()
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .ok_or(KeyError::NotARepo)
    };
    let (root, dir, common) = (next()?, next()?, cwd.join(next()?));
    if lines.next().is_some() || !root.is_absolute() || !dir.is_absolute() {
        return Err(KeyError::NotARepo);
    }
    Ok((root, dir, common))
}

fn compute_path(input: &KeyInput) -> Result<CacheKey, KeyError> {
    let cwd = input
        .cwd
        .canonicalize()
        .map_err(|e| KeyError::Io(e.to_string()))?;
    let (root, git_dir, common) = if input.class == InputClass::GitState {
        git_layout(&cwd)?
    } else {
        (repo_root(&cwd)?, PathBuf::new(), PathBuf::new())
    };
    let root = root.canonicalize().unwrap_or(root);
    let mut s = String::with_capacity(4096);

    let _ = writeln!(s, "{KEY_VERSION}");
    for a in input.argv {
        let _ = writeln!(s, "A {a}");
    }
    let _ = writeln!(s, "C {}", cwd.display());
    let _ = writeln!(s, "R {}", root.display());
    common_env_and_tools(input, &mut s)?;

    let status = || {
        git(
            &root,
            &[
                "status",
                "--porcelain=v2",
                "-z",
                "--branch",
                "--untracked-files=all",
            ],
        )
    };
    let (status, refs) = if input.class == InputClass::GitState {
        std::thread::scope(|scope| {
            let refs = std::thread::Builder::new()
                .spawn_scoped(scope, || {
                    git(
                        &root,
                        &["for-each-ref", "--format=%(objectname) %(refname)"],
                    )
                })
                .map_err(|e| KeyError::Io(e.to_string()))?;
            let status = status();
            let refs = refs
                .join()
                .map_err(|_| KeyError::Git("ref scan failed".into()))?;
            Ok::<_, KeyError>((status?, refs?))
        })?
    } else {
        (status()?, Vec::new())
    };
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
        InputClass::Version | InputClass::External => {
            unreachable!("compute dispatches these to compute_external")
        }
        InputClass::Build => build_inputs(&root, &mut s),
        InputClass::GitState => {
            let _ = writeln!(s, "F {}", blake3::hash(&refs).to_hex());
            if common != git_dir {
                let _ = writeln!(
                    s,
                    "common {} {}",
                    common.display(),
                    stat_sig(&common.join("config"))
                );
            }
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default();
            for cfg in [
                git_dir.join("config"),
                git_dir.join("config.worktree"),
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

/// Environment prefixes that change how test runners, linters and compilers behave.
const BUILD_ENV_PREFIXES: &[&str] = &[
    "CARGO",
    "RUST",
    "NODE_",
    "NPM_CONFIG_",
    "PYTHON",
    "PYTEST_",
    "VIRTUAL_ENV",
    "CONDA_",
    "GO",
    "CGO_",
    "JAVA_",
    "CI",
    "DATABASE_URL",
    "TZ",
];

/// Toolchains whose binary identifies the compiler/interpreter version.
const BUILD_TOOLCHAINS: &[&str] = &["rustc", "cargo", "node", "python3", "python", "go", "tsc"];

/// Inputs of a test/lint run that git doesn't see: installed dependencies (gitignored),
/// local env files, toolchain binaries and build-related environment variables. Paths in
/// git status are already covered by the common part of the key.
fn build_inputs(root: &Path, s: &mut String) {
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| BUILD_ENV_PREFIXES.iter().any(|p| k.starts_with(p)))
        .collect();
    env.sort();
    for (k, v) in env {
        let _ = writeln!(s, "e {k}={v}");
    }
    for marker in [
        "node_modules/.package-lock.json",
        "node_modules/.modules.yaml",
        "node_modules/.yarn-state.yml",
        ".pnp.cjs",
        ".venv/pyvenv.cfg",
        "venv/pyvenv.cfg",
        ".venv/lib",
        ".env",
        ".env.local",
        ".env.test",
        "rust-toolchain",
        "rust-toolchain.toml",
        ".tool-versions",
        ".nvmrc",
        ".python-version",
    ] {
        let _ = writeln!(s, "m {marker} {}", stat_sig(&root.join(marker)));
    }
    for t in BUILD_TOOLCHAINS {
        if let Some(bin) = which(t) {
            let real = bin.canonicalize().unwrap_or(bin);
            let _ = writeln!(s, "t {t} {} {}", real.display(), stat_sig(&real));
        }
    }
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
                deps: None,
            })
            .map(|k| k.digest)
        }
    }

    /// mtime granularity can be coarse; make sure a rewrite is observable.
    fn tick() {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    #[test]
    fn only_harmless_git_variables_keep_the_short_way() {
        for k in ["GIT_EDITOR", "GIT_PAGER", "GIT_TERMINAL_PROMPT", "PATH"] {
            assert!(!may_move_git(k), "{k}");
        }
        for k in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_CONFIG_COUNT",
            "GIT_NEW",
        ] {
            assert!(may_move_git(k), "{k}");
        }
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
            deps: None,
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

    #[cfg(unix)]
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
            deps: None,
        })
        .map(|k| k.digest)
    }

    /// Repo `r` plus a detached worktree of the same commit.
    #[cfg(unix)]
    fn worktrees() -> (Repo, PathBuf, tempfile::TempDir) {
        let r = Repo::new();
        let parent = tempfile::tempdir().unwrap();
        let wt = parent.path().join("wt");
        r.git(&["worktree", "add", "-q", "--detach", wt.to_str().unwrap()]);
        r.git(&["checkout", "-q", "--detach"]);
        (r, wt.canonicalize().unwrap(), parent)
    }

    #[cfg(unix)]
    #[test]
    fn linked_checkout_tracks_both_configs() {
        let (r, wt, _keep) = worktrees();
        let key = || key_at(&wt, "git status", KeyMode::Path).unwrap();
        let original = key();
        r.git(&["config", "status.showUntrackedFiles", "no"]);
        let updated = key();
        assert_ne!(original, updated);
        let (_, dir, _) = git_layout(&wt).unwrap();
        std::fs::write(dir.join("config.worktree"), "[status]\nshort = true\n").unwrap();
        assert_ne!(updated, key());
    }

    #[test]
    fn redirected_checkout_uses_the_real_root() {
        let r = Repo::new();
        let other = tempfile::tempdir().unwrap();
        r.git(&["config", "core.worktree", other.path().to_str().unwrap()]);
        assert_eq!(
            git_layout(&r.path()).unwrap().0.canonicalize().unwrap(),
            other.path().canonicalize().unwrap()
        );
    }

    #[test]
    fn a_dirty_submodule_changes_status() {
        let (r, child) = (Repo::new(), Repo::new());
        r.git(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            // Not `path()`: git can't clone from a canonical Windows path.
            child.0.path().to_str().unwrap(),
            "sub",
        ]);
        let clean = r.key("git status", "").unwrap();
        r.write("sub/a.txt", "changed");
        assert_ne!(clean, r.key("git status", "").unwrap());
    }

    #[cfg(unix)]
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

    #[cfg(unix)]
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

    #[cfg(unix)]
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

    #[cfg(unix)]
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

    fn dep_key(cwd: &Path, line: &str, stores: &DepStores) -> Result<(String, String), KeyError> {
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
            cwd,
            class,
            max_dirty_paths: 100,
            mode: KeyMode::Path,
            deps: Some(stores),
        })
        .map(|k| (k.digest, k.repo_root.display().to_string()))
    }

    /// A fake dependency store (not in any git repo) and two unrelated repos.
    fn store_and_repos() -> (tempfile::TempDir, DepStores, Repo, Repo) {
        let store = tempfile::tempdir().unwrap();
        let krate = store.path().join("idx/anyhow-1.0.0/src");
        std::fs::create_dir_all(&krate).unwrap();
        std::fs::write(krate.join("lib.rs"), "pub trait Context {}\n").unwrap();
        std::fs::write(krate.join("error.rs"), "pub struct Error;\n").unwrap();
        let stores = DepStores {
            roots: vec![store.path().canonicalize().unwrap()],
            vendor_dirs: vec!["node_modules".into(), "vendor".into()],
        };
        (store, stores, Repo::new(), Repo::new())
    }

    #[test]
    fn an_empty_git_directory_is_not_a_repository() {
        let d = tempfile::tempdir().unwrap();
        let inner = d.path().join("a/b");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::create_dir(d.path().join(".git")).unwrap();
        assert!(!inside_git_repo(&inner));
        std::fs::write(d.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        assert!(inside_git_repo(&inner));
    }

    #[cfg(unix)]
    #[test]
    fn dependency_reads_are_shared_across_repos_and_follow_content() {
        let (store, st, a, b) = store_and_repos();
        let krate = store
            .path()
            .canonicalize()
            .unwrap()
            .join("idx/anyhow-1.0.0");
        let cat = format!("rtk read {}/src/lib.rs", krate.display());
        let rg = format!("rtk rg -n Context {}", krate.display());
        for line in [&cat, &rg] {
            let ka = dep_key(&a.path(), line, &st).unwrap();
            let kb = dep_key(&b.path(), line, &st).unwrap();
            assert_eq!(ka, kb, "different repos, same dependency read: {line}");
            assert_eq!(ka.1, DEPS_REPO);
        }
        // A different repo state doesn't matter...
        b.write("a.txt", "changed\n");
        assert_eq!(
            dep_key(&a.path(), &rg, &st).unwrap(),
            dep_key(&b.path(), &rg, &st).unwrap()
        );
        // ...but the dependency's contents do, including a new file deep in the tree.
        let before = dep_key(&a.path(), &rg, &st).unwrap();
        tick();
        std::fs::write(krate.join("src/lib.rs"), "pub trait Context { fn c(); }\n").unwrap();
        assert_ne!(dep_key(&a.path(), &rg, &st).unwrap(), before);
        let before = dep_key(&a.path(), &rg, &st).unwrap();
        std::fs::create_dir_all(krate.join("src/deep")).unwrap();
        std::fs::write(krate.join("src/deep/x.rs"), "").unwrap();
        assert_ne!(dep_key(&a.path(), &rg, &st).unwrap(), before);
        // Searching from inside the store (cwd scope) works too.
        let (k, repo) = dep_key(&krate, "rg Context", &st).unwrap();
        assert_eq!(repo, DEPS_REPO);
        assert!(!k.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn vendored_files_share_by_content_but_not_vendored_trees() {
        let (_store, st, a, b) = store_and_repos();
        for r in [&a, &b] {
            r.write("node_modules/left-pad/index.js", "module.exports = 1;\n");
        }
        let cat = "cat node_modules/left-pad/index.js";
        assert_eq!(
            dep_key(&a.path(), cat, &st).unwrap(),
            dep_key(&b.path(), cat, &st).unwrap()
        );
        b.write("node_modules/left-pad/index.js", "module.exports = 2;\n");
        assert_ne!(
            dep_key(&a.path(), cat, &st).unwrap(),
            dep_key(&b.path(), cat, &st).unwrap()
        );
        // A recursive search in a repo's vendored tree obeys the repo's ignores: path mode.
        let (_, repo) =
            dep_key(&a.path(), "rg exports node_modules/left-pad", &st).unwrap_or_default();
        assert_ne!(repo, DEPS_REPO);
    }

    #[test]
    fn not_dependency_reads_fall_back_to_repo_keys() {
        let (store, st, a, _b) = store_and_repos();
        let krate = store
            .path()
            .canonicalize()
            .unwrap()
            .join("idx/anyhow-1.0.0");
        let mixed = format!("rg Context {} src", krate.display());
        // Not a dependency key (path mode may then refuse it altogether: also fine).
        let not_dep = |line: &str| dep_key(&a.path(), line, &st).map_or(true, |k| k.1 != DEPS_REPO);
        assert!(not_dep(&mixed), "repo path mixed in");
        assert!(
            not_dep(&format!("ls {}", krate.display())),
            "ls prints metadata"
        );
        // A store inside a git repo: rg would apply that repo's ignore rules.
        let in_repo = DepStores {
            roots: vec![a.path()],
            vendor_dirs: vec![],
        };
        let r = dep_key(&a.path(), "rg Context src", &in_repo);
        assert_ne!(r.map(|k| k.1).unwrap_or_default(), DEPS_REPO);
    }

    fn ext_key(cwd: &Path, line: &str) -> (String, String) {
        let argv: Vec<String> = line.split(' ').map(String::from).collect();
        let c = crate::config::CacheConfig {
            external: vec!["gh pr list".into()],
            ..Default::default()
        };
        let class = crate::cmdline::classify(&argv, &c).expect("classified");
        let k = compute(&KeyInput {
            argv: &argv,
            cwd,
            class,
            max_dirty_paths: 100,
            mode: KeyMode::Path,
            deps: None,
        })
        .unwrap();
        (k.digest, k.repo_root.display().to_string())
    }

    #[test]
    fn version_keys_ignore_the_repo_but_not_toolchain_files() {
        let (a, b) = (Repo::new(), Repo::new());
        b.write("a.txt", "dirty\n");
        let (ka, repo) = ext_key(&a.path(), "git --version");
        assert_eq!(repo, EXTERNAL_REPO);
        assert_eq!(
            ka,
            ext_key(&b.path(), "git --version").0,
            "repo state is irrelevant"
        );
        b.write(".nvmrc", "20\n");
        assert_ne!(
            ext_key(&a.path(), "node --version").0,
            ext_key(&b.path(), "node --version").0,
            "a toolchain file picks another version"
        );
    }

    #[test]
    fn gh_keys_follow_the_repos_remotes() {
        let (a, b) = (Repo::new(), Repo::new());
        for r in [&a, &b] {
            r.git(&["remote", "add", "origin", "https://github.com/o/r.git"]);
        }
        assert_eq!(
            ext_key(&a.path(), "gh pr list").0,
            ext_key(&b.path(), "gh pr list").0
        );
        b.git(&[
            "remote",
            "set-url",
            "origin",
            "https://github.com/o/other.git",
        ]);
        assert_ne!(
            ext_key(&a.path(), "gh pr list").0,
            ext_key(&b.path(), "gh pr list").0
        );
    }
}
