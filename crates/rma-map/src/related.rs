//! M7: which other local repositories (or directories) a repo depends on, so their API maps
//! can be served to sessions working in it.
//!
//! Detected: Cargo `path` dependencies and `git` dependencies (through Cargo.lock and the
//! Cargo git checkouts), Go `replace` directives with local paths, package.json `file:` /
//! `link:` dependencies and `workspace:` dependencies resolved through the workspace
//! globs (pnpm-workspace.yaml, package.json `workspaces`), plus `[map] related` paths from
//! the config. Dependencies inside the repo itself (workspace members in it) are not
//! "related repos".

use crate::git;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct Related {
    /// Package / module name when known, else the directory name.
    pub name: String,
    /// Canonical directory.
    pub path: PathBuf,
    /// How it was found, e.g. "Cargo path dep (crates/x/Cargo.toml)".
    pub via: String,
}

/// Manifests read per repo (large monorepos: the first ones, sorted).
const MAX_MANIFESTS: usize = 200;

/// Related directories of the repo at `root`, deduplicated by path, sorted by name.
/// `manual` entries are absolute, `~/`-prefixed or relative to `root`.
pub fn detect(root: &Path, manual: &[String]) -> Vec<Related> {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut out: Vec<Related> = Vec::new();
    let mut add = |name: String, dir: PathBuf, via: String| {
        let Ok(dir) = dir.canonicalize() else { return };
        if !dir.is_dir() || dir.starts_with(&root) || out.iter().any(|r| r.path == dir) {
            return;
        }
        out.push(Related {
            name,
            path: dir,
            via,
        });
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    for m in manual {
        let p = match (m.strip_prefix("~/"), &home) {
            (Some(rest), Some(h)) => h.join(rest),
            _ => root.join(m),
        };
        add(dir_name(&p), p, "configured ([map] related)".into());
    }
    let files = manifests(&root);
    for f in files.iter().filter(|f| file_name(f) == "Cargo.toml") {
        for (name, dir) in cargo_path_deps(&root.join(f)) {
            add(name, dir, format!("Cargo path dep ({f})"));
        }
    }
    let checkouts = std::env::var_os("CARGO_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".cargo")))
        .map(|c| c.join("git/checkouts"));
    for f in files.iter().filter(|f| file_name(f) == "Cargo.lock") {
        let Some(checkouts) = &checkouts else { break };
        for (name, dir) in cargo_git_deps(&root.join(f), checkouts) {
            add(name, dir, format!("Cargo git dep ({f})"));
        }
    }
    for f in files.iter().filter(|f| file_name(f) == "go.mod") {
        for (name, dir) in go_replaces(&root.join(f)) {
            add(name, dir, format!("go.mod replace ({f})"));
        }
    }
    let members = workspace_members(&root);
    for f in files.iter().filter(|f| file_name(f) == "package.json") {
        for (name, dir) in npm_links(&root.join(f)) {
            add(name, dir, format!("package.json link ({f})"));
        }
        for name in npm_workspace_deps(&root.join(f)) {
            if let Some((_, dir)) = members.iter().find(|(n, _)| *n == name) {
                add(name, dir.clone(), format!("package.json workspace: ({f})"));
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name).then(a.path.cmp(&b.path)));
    out
}

fn file_name(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

fn dir_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

/// Manifest files tracked or untracked-but-not-ignored in the repo (vendored copies under
/// node_modules or vendor are skipped).
fn manifests(root: &Path) -> Vec<String> {
    let Ok(raw) = git(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            "Cargo.toml",
            "**/Cargo.toml",
            "Cargo.lock",
            "**/Cargo.lock",
            "go.mod",
            "**/go.mod",
            "package.json",
            "**/package.json",
        ],
    ) else {
        return vec![];
    };
    let mut v: Vec<String> = raw
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .filter(|p| {
            !p.split('/')
                .any(|c| matches!(c, "node_modules" | "vendor" | "third_party"))
        })
        .collect();
    v.sort();
    v.dedup();
    v.truncate(MAX_MANIFESTS);
    v
}

/// `path = "..."` entries in every dependency table of a Cargo.toml.
fn cargo_path_deps(manifest: &Path) -> Vec<(String, PathBuf)> {
    let Some(doc) = std::fs::read_to_string(manifest)
        .ok()
        .and_then(|s| s.parse::<toml::Table>().ok())
    else {
        return vec![];
    };
    let base = manifest.parent().unwrap_or(Path::new("."));
    let mut tables: Vec<&toml::Table> = Vec::new();
    fn deps(t: &toml::Table) -> Vec<&toml::Table> {
        ["dependencies", "dev-dependencies", "build-dependencies"]
            .iter()
            .filter_map(|k| t.get(*k).and_then(toml::Value::as_table))
            .collect()
    }
    tables.extend(deps(&doc));
    if let Some(ws) = doc.get("workspace").and_then(toml::Value::as_table) {
        tables.extend(deps(ws));
    }
    if let Some(targets) = doc.get("target").and_then(toml::Value::as_table) {
        for t in targets.values().filter_map(toml::Value::as_table) {
            tables.extend(deps(t));
        }
    }
    let mut out = Vec::new();
    for t in tables {
        for (key, v) in t {
            let Some(spec) = v.as_table() else { continue };
            if let Some(p) = spec.get("path").and_then(toml::Value::as_str) {
                let name = spec
                    .get("package")
                    .and_then(toml::Value::as_str)
                    .unwrap_or(key);
                out.push((name.to_string(), base.join(p)));
            }
        }
    }
    out
}

/// Git dependencies pinned in Cargo.lock, located in Cargo's git checkouts
/// (`$CARGO_HOME/git/checkouts/<repo>-<hash>/<7-char commit>/`, then the package's own
/// directory inside it).
fn cargo_git_deps(lock: &Path, checkouts: &Path) -> Vec<(String, PathBuf)> {
    let Some(doc) = std::fs::read_to_string(lock)
        .ok()
        .and_then(|s| s.parse::<toml::Table>().ok())
    else {
        return vec![];
    };
    let mut out = Vec::new();
    let packages = doc.get("package").and_then(toml::Value::as_array);
    for p in packages
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_table)
    {
        let (Some(name), Some(source)) = (
            p.get("name").and_then(toml::Value::as_str),
            p.get("source").and_then(toml::Value::as_str),
        ) else {
            continue;
        };
        let Some(url) = source.strip_prefix("git+") else {
            continue;
        };
        let Some((url, commit)) = url.rsplit_once('#') else {
            continue;
        };
        let repo = url
            .split(['?', '#'])
            .next()
            .unwrap_or(url)
            .trim_end_matches('/')
            .trim_end_matches(".git")
            .rsplit('/')
            .next()
            .unwrap_or("");
        if repo.is_empty() || commit.len() < 7 {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(checkouts) else {
            continue;
        };
        for e in rd.filter_map(Result::ok) {
            let dir_name = e.file_name().to_string_lossy().into_owned();
            let Some(rest) = dir_name.strip_prefix(repo) else {
                continue;
            };
            if !rest.starts_with('-') {
                continue;
            }
            let co = e.path().join(&commit[..7]);
            if let Some(dir) = find_package(&co, name) {
                out.push((name.to_string(), dir));
                break;
            }
        }
    }
    out
}

/// The directory of package `name` in a checkout (its root or a workspace member, two
/// levels deep at most).
fn find_package(checkout: &Path, name: &str) -> Option<PathBuf> {
    let is = |d: &Path| {
        std::fs::read_to_string(d.join("Cargo.toml"))
            .ok()
            .and_then(|s| s.parse::<toml::Table>().ok())
            .and_then(|t| t.get("package")?.get("name")?.as_str().map(|n| n == name))
            .unwrap_or(false)
    };
    if is(checkout) {
        return Some(checkout.to_path_buf());
    }
    let mut level = vec![checkout.to_path_buf()];
    for _ in 0..2 {
        let mut next = Vec::new();
        for d in &level {
            for e in std::fs::read_dir(d).ok()?.filter_map(Result::ok) {
                let p = e.path();
                let hidden = e.file_name().to_string_lossy().starts_with('.');
                if p.is_dir() && !hidden && e.file_name() != "target" {
                    if is(&p) {
                        return Some(p);
                    }
                    next.push(p);
                }
            }
        }
        level = next;
    }
    None
}

/// `replace mod => ./local/path` (single-line or block) with a local target.
fn go_replaces(gomod: &Path) -> Vec<(String, PathBuf)> {
    let Ok(text) = std::fs::read_to_string(gomod) else {
        return vec![];
    };
    let base = gomod.parent().unwrap_or(Path::new("."));
    let mut out = Vec::new();
    let mut in_block = false;
    for line in text.lines() {
        let l = line.split("//").next().unwrap_or("").trim();
        let body = if in_block {
            if l == ")" {
                in_block = false;
                continue;
            }
            l
        } else if l == "replace (" {
            in_block = true;
            continue;
        } else if let Some(rest) = l.strip_prefix("replace ") {
            rest.trim()
        } else {
            continue;
        };
        let Some((from, to)) = body.split_once("=>") else {
            continue;
        };
        let to = to.split_whitespace().next().unwrap_or("");
        if to.starts_with("./") || to.starts_with("../") || to.starts_with('/') {
            let module = from.split_whitespace().next().unwrap_or(to);
            out.push((module.to_string(), base.join(to)));
        }
    }
    out
}

/// `"name": "file:../x"` / `"link:../x"` in a package.json's dependency maps.
fn npm_links(pkg: &Path) -> Vec<(String, PathBuf)> {
    let Some(doc) = std::fs::read_to_string(pkg)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
    else {
        return vec![];
    };
    let base = pkg.parent().unwrap_or(Path::new("."));
    let mut out = Vec::new();
    for k in [
        "dependencies",
        "devDependencies",
        "peerDependencies",
        "optionalDependencies",
    ] {
        let Some(m) = doc.get(k).and_then(|v| v.as_object()) else {
            continue;
        };
        for (name, v) in m {
            let Some(spec) = v.as_str() else { continue };
            let target = spec
                .strip_prefix("file:")
                .or_else(|| spec.strip_prefix("link:"));
            // A file: tarball isn't a directory; `add` drops it.
            if let Some(t) = target {
                out.push((name.clone(), base.join(t)));
            }
        }
    }
    out
}

/// Names of `workspace:` dependencies in a package.json.
fn npm_workspace_deps(pkg: &Path) -> Vec<String> {
    let Some(doc) = std::fs::read_to_string(pkg)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
    else {
        return vec![];
    };
    let mut out = Vec::new();
    for k in [
        "dependencies",
        "devDependencies",
        "peerDependencies",
        "optionalDependencies",
    ] {
        if let Some(m) = doc.get(k).and_then(|v| v.as_object()) {
            for (name, v) in m {
                if v.as_str().is_some_and(|s| s.starts_with("workspace:")) {
                    out.push(name.clone());
                }
            }
        }
    }
    out
}

/// Workspace members declared at the repo root: `(package name, directory)`. Patterns come
/// from pnpm-workspace.yaml (`packages:` list) and package.json `workspaces` (array or
/// `{ packages: [...] }`); supported forms are a plain path and a path ending in `/*` or
/// `/**` (one level of directories; `**` is not walked deeper). Negated patterns are skipped.
fn workspace_members(root: &Path) -> Vec<(String, PathBuf)> {
    let mut patterns: Vec<String> = Vec::new();
    if let Ok(y) = std::fs::read_to_string(root.join("pnpm-workspace.yaml")) {
        let mut in_packages = false;
        for line in y.lines() {
            let t = line.trim();
            if !line.starts_with(char::is_whitespace) && !t.is_empty() {
                in_packages = t.starts_with("packages:");
                continue;
            }
            if let Some(item) = t.strip_prefix("- ").filter(|_| in_packages) {
                patterns.push(item.trim().trim_matches(['\'', '"']).to_string());
            }
        }
    }
    if let Some(doc) = std::fs::read_to_string(root.join("package.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
    {
        let ws = doc.get("workspaces");
        let list = ws.and_then(|w| w.as_array()).or_else(|| {
            ws.and_then(|w| w.get("packages"))
                .and_then(|p| p.as_array())
        });
        patterns.extend(
            list.into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(String::from)),
        );
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    for p in patterns.iter().filter(|p| !p.starts_with('!')) {
        let (base, children) = match p.strip_suffix("/**").or_else(|| p.strip_suffix("/*")) {
            Some(b) => (b, true),
            None => (p.as_str(), false),
        };
        if base.contains('*') {
            continue;
        }
        let base = root.join(base);
        if !children {
            dirs.push(base);
        } else if let Ok(rd) = std::fs::read_dir(&base) {
            dirs.extend(
                rd.filter_map(Result::ok)
                    .map(|e| e.path())
                    .filter(|d| d.is_dir()),
            );
        }
    }
    dirs.into_iter()
        .filter_map(|d| {
            let doc: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(d.join("package.json")).ok()?)
                    .ok()?;
            Some((doc.get("name")?.as_str()?.to_string(), d))
        })
        .collect()
}

/// One line per related directory, for the injected repo map and the CLI.
pub fn summary(related: &[Related]) -> String {
    if related.is_empty() {
        return String::new();
    }
    let mut s = String::from("Related repos (API maps: MCP rma_deps_map name=…):\n");
    for r in related {
        s.push_str(&format!("  {} {} [{}]\n", r.name, r.path.display(), r.via));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        let ok = Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir)
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }

    fn write(p: &Path, s: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }

    #[test]
    fn detects_path_replace_and_link_dependencies_outside_the_repo() {
        let t = tempfile::tempdir().unwrap();
        let b = t.path().join("b");
        repo(&b);
        for d in ["liba", "gomod", "jslib", "manual"] {
            std::fs::create_dir_all(t.path().join(d)).unwrap();
        }
        write(
            &b.join("Cargo.toml"),
            "[package]\nname = \"b\"\n[dependencies]\nliba = { path = \"../liba\" }\n\
             inner = { path = \"crates/inner\" }\nserde = \"1\"\n\
             [target.'cfg(unix)'.dev-dependencies]\nren = { path = \"../liba\", package = \"liba\" }\n",
        );
        write(
            &b.join("crates/inner/Cargo.toml"),
            "[package]\nname = \"inner\"\n",
        );
        write(
            &b.join("svc/go.mod"),
            "module x\n\nreplace example.com/m => ../../gomod\nreplace (\n  a.b/c v1.0.0 => a.b/d v1.0.0\n)\n",
        );
        write(
            &b.join("web/package.json"),
            r#"{"dependencies": {"jslib": "file:../../jslib", "ws": "workspace:*", "react": "^18"}}"#,
        );
        let got: Vec<(String, String)> = detect(&b, &["../manual".into()])
            .into_iter()
            .map(|r| (r.name, dir_name(&r.path)))
            .collect();
        assert_eq!(
            got,
            [
                ("example.com/m".into(), "gomod".into()),
                ("jslib".into(), "jslib".into()),
                ("liba".into(), "liba".into()),
                ("manual".into(), "manual".into()),
            ]
        );
    }

    #[test]
    fn workspace_links_outside_the_repo_are_related_inside_are_not() {
        let t = tempfile::tempdir().unwrap();
        let app = t.path().join("app");
        repo(&app);
        write(
            &app.join("pnpm-workspace.yaml"),
            "packages:\n  - 'pkgs/*'\n  - \"../shared/*\"\n  - '!**/test'\nother: x\n",
        );
        write(&app.join("pkgs/ui/package.json"), r#"{"name": "@a/ui"}"#);
        write(
            &t.path().join("shared/core/package.json"),
            r#"{"name": "@a/core"}"#,
        );
        write(
            &app.join("package.json"),
            r#"{"dependencies": {"@a/ui": "workspace:*", "@a/core": "workspace:^1"}}"#,
        );
        let got: Vec<(String, String)> = detect(&app, &[])
            .into_iter()
            .map(|r| (r.name, r.via))
            .collect();
        assert_eq!(
            got,
            [(
                "@a/core".to_string(),
                "package.json workspace: (package.json)".to_string()
            )]
        );
    }

    #[test]
    fn cargo_git_dependencies_resolve_to_their_checkout() {
        let t = tempfile::tempdir().unwrap();
        let co = t
            .path()
            .join("cargo/git/checkouts/tool-0123abcd/abcdef1/crates/core");
        write(&co.join("Cargo.toml"), "[package]\nname = \"tool-core\"\n");
        let lock = t.path().join("Cargo.lock");
        write(
            &lock,
            "[[package]]\nname = \"tool-core\"\nversion = \"0.1.0\"\n\
             source = \"git+https://github.com/o/tool.git?branch=main#abcdef1234567890\"\n",
        );
        let got = cargo_git_deps(&lock, &t.path().join("cargo/git/checkouts"));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "tool-core");
        assert!(got[0].1.ends_with("abcdef1/crates/core"));
    }
}
