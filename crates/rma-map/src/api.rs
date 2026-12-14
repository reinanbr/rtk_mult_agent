//! M7: API map of a dependency (a crate, Go module or package another repo links to):
//! its public items, one per line, so a session in the dependent repo can see what the
//! dependency offers without reading its sources.
//!
//! Extraction is line-based (regular expressions on declarations), not a parser: an item
//! split across lines shows only its first line, and items produced by macros or code
//! generation are missed. Test files are skipped.

use crate::{git, RepoMap};
use anyhow::Result;
use regex::Regex;
use std::path::Path;
use std::sync::OnceLock;

/// Source files larger than this are skipped (generated code, bundles).
const MAX_FILE_BYTES: u64 = 512 * 1024;
/// Files considered when the directory is not in a git repo (walked directly).
const MAX_WALK_FILES: usize = 20_000;
/// A signature longer than this is cut.
const MAX_SIG_CHARS: usize = 140;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Lang {
    Rust,
    Go,
    Js,
    Python,
}

fn lang(path: &str) -> Option<Lang> {
    let ext = path.rsplit_once('.')?.1;
    let l = match ext {
        "rs" => Lang::Rust,
        "go" => Lang::Go,
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => Lang::Js,
        "py" => Lang::Python,
        _ => return None,
    };
    let name = path.rsplit('/').next().unwrap_or(path);
    let test = path.split('/').any(|c| {
        matches!(
            c,
            "tests" | "test" | "__tests__" | "testdata" | "benches" | "examples"
        )
    }) || name.ends_with("_test.go")
        || name.contains(".test.")
        || name.contains(".spec.")
        || (l == Lang::Python && (name.starts_with("test_") || name.ends_with("_test.py")));
    (!test).then_some(l)
}

fn patterns(l: Lang) -> &'static Regex {
    static RS: OnceLock<Regex> = OnceLock::new();
    static GO: OnceLock<Regex> = OnceLock::new();
    static JS: OnceLock<Regex> = OnceLock::new();
    static PY: OnceLock<Regex> = OnceLock::new();
    let (cell, src) = match l {
        // `pub` only (not `pub(crate)` / `pub(super)`); macro_rules follow #[macro_export].
        Lang::Rust => (
            &RS,
            r"^\s*pub\s+(?:(?:async|unsafe|const|extern\s+\S+)\s+)*(?:fn|struct|enum|trait|type|const|static|mod|union|use)\b",
        ),
        // Exported (capitalized) top-level declarations, methods included.
        Lang::Go => (
            &GO,
            r"^(?:func\s+(?:\([^)]*\)\s*)?[A-Z]|type\s+[A-Z]|var\s+[A-Z]|const\s+[A-Z])",
        ),
        Lang::Js => (
            &JS,
            r"^export\s+(?:default\s+)?(?:declare\s+)?(?:async\s+)?(?:function\*?|class|abstract\s+class|const|let|var|interface|type|enum|namespace)\b|^export\s*\{|^export\s+\*",
        ),
        // Top-level public functions and classes.
        Lang::Python => (&PY, r"^(?:async\s+)?(?:def|class)\s+[A-Za-z]\w*"),
    };
    cell.get_or_init(|| Regex::new(src).expect("valid pattern"))
}

/// The public items of one source file: `(line number, signature)`.
fn items(l: Lang, text: &str) -> Vec<(usize, String)> {
    let re = patterns(l);
    let mut out = Vec::new();
    let mut macro_export = false;
    for (i, line) in text.lines().enumerate() {
        let t = line.trim_start();
        if l == Lang::Rust {
            if t.starts_with("#[macro_export") {
                macro_export = true;
                continue;
            }
            if macro_export && t.starts_with("macro_rules!") {
                out.push((i + 1, sig(t)));
            }
            if !t.starts_with("#[") && !t.is_empty() {
                macro_export = false;
            }
            // Rust items may be indented (impl blocks): `pub fn` inside `impl X` is API.
        } else if line.starts_with(char::is_whitespace) {
            continue;
        }
        if re.is_match(line) {
            out.push((i + 1, sig(t)));
        }
    }
    out
}

/// Names of the public items of a source file (for the repo map), in order, deduplicated.
/// `None` for unsupported languages and test files.
pub(crate) fn names(path: &str, text: &str) -> Option<Vec<String>> {
    static NAME: OnceLock<Regex> = OnceLock::new();
    let re = NAME.get_or_init(|| {
        Regex::new(
            r"(?:\b(?:fn|struct|enum|trait|type|const|static|mod|union|class|interface|def|function\*?|let|var|namespace)\s+|macro_rules!\s*|^func\s+\([^)]*\)\s*|^func\s+)([A-Za-z_][A-Za-z0-9_]*)",
        )
        .expect("valid pattern")
    });
    let l = lang(path)?;
    let mut out: Vec<String> = Vec::new();
    for (_, sig) in items(l, text) {
        let Some(c) = re.captures(&sig) else { continue };
        let Some(n) = c.get(1) else { continue };
        let n = n.as_str().to_string();
        if !out.contains(&n) {
            out.push(n);
        }
    }
    Some(out)
}

/// Is this a test file or a file under a test directory (any language)?
pub(crate) fn is_test_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    path.split('/')
        .any(|c| matches!(c, "tests" | "test" | "__tests__" | "spec" | "specs"))
        || name.ends_with("_test.go")
        || name.ends_with("_test.py")
        || name.ends_with("_spec.rb")
        || name.contains(".test.")
        || name.contains(".spec.")
        || (name.starts_with("test_") && name.ends_with(".py"))
        || (name.ends_with("Test.java") || name.ends_with("Tests.cs"))
}

/// A declaration's first line, without its body.
fn sig(line: &str) -> String {
    let mut s = line.trim_end();
    for end in [" {", "{", " =>"] {
        if let Some(i) = s.find(end) {
            if i > 0 {
                s = &s[..i];
                break;
            }
        }
    }
    let s = s.trim_end_matches([';', ':', '{', ' ']).trim_end();
    let mut out: String = s.chars().take(MAX_SIG_CHARS).collect();
    if s.chars().count() > MAX_SIG_CHARS {
        out.push('…');
    }
    out
}

/// Source files under `dir`, relative to it, sorted: git's view when `dir` is in a
/// repository (ignored files excluded), otherwise a walk (hidden, `target` and
/// `node_modules` directories skipped).
pub(crate) fn source_files(dir: &Path) -> Result<Vec<String>> {
    let mut paths: Vec<String> = match git(
        dir,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            ".",
        ],
    ) {
        Ok(raw) => raw
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect(),
        Err(_) => walk(dir),
    };
    paths.retain(|p| lang(p).is_some());
    paths.sort();
    paths.dedup();
    Ok(paths)
}

fn walk(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.filter_map(Result::ok) {
            let name = e.file_name().to_string_lossy().into_owned();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if !name.starts_with('.') && name != "target" && name != "node_modules" {
                    stack.push(e.path());
                }
            } else if ft.is_file() {
                if let Ok(rel) = e.path().strip_prefix(dir) {
                    out.push(rel.display().to_string());
                }
                if out.len() >= MAX_WALK_FILES {
                    return out;
                }
            }
        }
    }
    out
}

/// API map of `dir`. Over `max_chars`, files are dropped from the end and the map says
/// how many were left out (level 1).
pub fn build(dir: &Path, max_chars: usize) -> Result<RepoMap> {
    let files = source_files(dir)?;
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "dependency".into());
    let mut text = format!(
        "API map: {name} ({}). Public items, first line of each declaration (file:line).\n",
        dir.display()
    );
    let mut shown = 0usize;
    let mut with_items = 0usize;
    let mut level = 0u8;
    for f in &files {
        let Some(l) = lang(f) else { continue };
        let p = dir.join(f);
        if std::fs::metadata(&p).map_or(true, |m| m.len() > MAX_FILE_BYTES) {
            continue;
        }
        let Ok(src) = std::fs::read_to_string(&p) else {
            continue;
        };
        let its = items(l, &src);
        if its.is_empty() {
            continue;
        }
        with_items += 1;
        let mut block = format!("{f}\n");
        for (line, s) in its {
            block.push_str(&format!("  {line}: {s}\n"));
        }
        // Keep room for the closing note.
        if text.len() + block.len() + 80 > max_chars {
            level = 1;
            continue;
        }
        text.push_str(&block);
        shown += 1;
    }
    if level == 1 {
        text.push_str(&format!(
            "[{} of {with_items} files with public items shown; raise max_chars for more]\n",
            shown
        ));
    } else if with_items == 0 {
        text.push_str("(no public items found in Rust, Go, JS/TS or Python sources)\n");
    }
    Ok(RepoMap {
        text,
        files: shown,
        level,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_public_items_only() {
        let src = "pub fn a(x: u8) -> u8 {\n    x\n}\nfn private() {}\npub(crate) fn b() {}\n\
                   pub struct S;\nimpl S {\n    pub fn new() -> Self { S }\n    fn hidden() {}\n}\n\
                   #[macro_export]\nmacro_rules! m { () => {} }\npub async fn c() {}\n\
                   pub trait T: Sized {\n";
        let got: Vec<String> = items(Lang::Rust, src).into_iter().map(|(_, s)| s).collect();
        assert_eq!(
            got,
            [
                "pub fn a(x: u8) -> u8",
                "pub struct S",
                "pub fn new() -> Self",
                "macro_rules! m",
                "pub async fn c()",
                "pub trait T: Sized"
            ]
        );
    }

    #[test]
    fn go_js_python_exported_items() {
        let go = "func Exported(a int) error {\nfunc private() {}\nfunc (s *S) Method() {\n\
                  type Config struct {\nvar Err = x\n\tfunc Inner() {}\n";
        let got: Vec<String> = items(Lang::Go, go).into_iter().map(|(_, s)| s).collect();
        assert_eq!(
            got,
            [
                "func Exported(a int) error",
                "func (s *S) Method()",
                "type Config struct",
                "var Err = x"
            ]
        );
        let js =
            "export function f(a: string): number {\nfunction g() {}\nexport default class C {\n\
                  export const x = 1;\nexport { a, b };\n";
        assert_eq!(items(Lang::Js, js).len(), 4);
        let py = "def public(a):\ndef _private():\nclass Thing:\n    def method(self):\n";
        let got: Vec<String> = items(Lang::Python, py)
            .into_iter()
            .map(|(_, s)| s)
            .collect();
        assert_eq!(got, ["def public(a)", "class Thing"]);
    }

    #[test]
    fn item_names() {
        let rs = "pub fn alpha(x: u8) {}\npub struct Beta;\npub use x::y;\nimpl Beta {\n    pub fn new() -> Self {}\n}\n";
        assert_eq!(names("src/a.rs", rs).unwrap(), ["alpha", "Beta", "new"]);
        let go = "func (s *S) Method() {\nfunc Run() {\ntype Config struct {\n";
        assert_eq!(names("a.go", go).unwrap(), ["Method", "Run", "Config"]);
        let ts = "export async function load() {\nexport default class App {\nexport { a };\n";
        assert_eq!(names("src/x.ts", ts).unwrap(), ["load", "App"]);
        assert!(names("tests/it.rs", rs).is_none());
        assert!(names("README.md", "").is_none());
        assert!(is_test_path("crates/x/tests/a.rs") && is_test_path("pkg/a_test.go"));
        assert!(!is_test_path("src/testing_utils.rs"));
    }

    #[test]
    fn tests_are_skipped_and_the_budget_is_respected() {
        assert!(lang("src/lib.rs").is_some());
        for t in [
            "tests/it.rs",
            "a_test.go",
            "x.test.ts",
            "test_a.py",
            "examples/e.rs",
        ] {
            assert!(lang(t).is_none(), "{t}");
        }
        let d = tempfile::tempdir().unwrap();
        for i in 0..20 {
            std::fs::write(
                d.path().join(format!("m{i:02}.rs")),
                "pub fn some_function_with_a_long_name() {}\n",
            )
            .unwrap();
        }
        let m = build(d.path(), 600).unwrap();
        assert!(m.text.len() <= 600, "{}", m.text.len());
        assert_eq!(m.level, 1);
        assert!(m.text.contains("of 20 files with public items shown"));
        let full = build(d.path(), 100_000).unwrap();
        assert_eq!((full.files, full.level), (20, 0));
    }
}
