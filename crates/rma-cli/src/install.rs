//! `init` / `uninstall`: file handling around [`crate::settings`].
//!
//! Safety rules:
//! - `--dry-run` writes nothing.
//! - Before the first modification we keep the original bytes (or "file did not exist").
//! - Uninstall restores those bytes exactly if the file is still what we wrote; if someone
//!   edited it since, we remove only our entries and undo our narrowing of RTK's entry.
//! - Writes are atomic (temp file + rename in the same directory).

use crate::settings::{self, Narrowing};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// `<project>/.claude/settings.local.json` (default; personal, not committed).
    Project,
    /// `~/.claude/settings.json` (or `$CLAUDE_CONFIG_DIR/settings.json`).
    Global,
}

#[derive(Debug, Serialize, Deserialize)]
struct InstallState {
    settings_path: PathBuf,
    /// Original file content; `None` if the file didn't exist before we created it.
    original: Option<String>,
    /// Exactly what we last wrote.
    written: String,
    narrowed: Vec<Narrowing>,
    /// `permissions.allow` rules we added (`rma setup --allow-reads`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    allowed: Vec<String>,
}

pub fn claude_config_dir() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".claude")
        })
}

pub fn project_root(start: &Path) -> PathBuf {
    std::process::Command::new("git")
        .arg("-C")
        .arg(start)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
        .unwrap_or_else(|| start.to_path_buf())
}

pub fn settings_path(scope: Scope, project: &Path) -> PathBuf {
    match scope {
        Scope::Project => project.join(".claude").join("settings.local.json"),
        Scope::Global => claude_config_dir().join("settings.json"),
    }
}

/// The hook command we register: absolute path of `rma` next to this binary if present,
/// else this binary. Absolute so hooks don't depend on Claude Code's PATH.
pub fn our_hook_command() -> String {
    format!("{} hook claude", our_bin().display())
}

/// The `rma` binary next to the running one (falls back to the running binary).
pub fn our_bin() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("rma"));
    let rma = exe.with_file_name(format!("rma{}", std::env::consts::EXE_SUFFIX));
    if rma.is_file() {
        rma
    } else {
        exe
    }
}

fn state_path(settings_path: &Path) -> PathBuf {
    let name: String = settings_path
        .display()
        .to_string()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    rma_core::paths::backups_dir().join(format!("{name}.json"))
}

fn read_opt(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| path.display().to_string()),
    }
}

fn parse_settings(text: Option<&str>, path: &Path) -> Result<Value> {
    match text.map(|t| t.trim_start_matches('\u{feff}')) {
        None => Ok(serde_json::json!({})),
        Some(t) if t.trim().is_empty() => Ok(serde_json::json!({})),
        Some(t) => serde_json::from_str(t)
            .with_context(|| format!("{} is not valid JSON; not touching it", path.display())),
    }
}

fn render(v: &Value) -> Result<String> {
    Ok(serde_json::to_string_pretty(v)? + "\n")
}

fn write_atomic(path: &Path, content: &str) -> Result<()> {
    // `rma account` dirs link settings.json to ~/.claude: write through the link, or the
    // rename would turn it into this account's own copy.
    let resolved = std::fs::canonicalize(path).ok();
    let path = resolved.as_deref().unwrap_or(path);
    let dir = path.parent().context("settings path has no parent")?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.rma-tmp",
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    std::fs::write(&tmp, content)?;
    if let Ok(meta) = std::fs::metadata(path) {
        std::fs::set_permissions(&tmp, meta.permissions())?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub struct Plan {
    pub path: PathBuf,
    pub changes: Vec<String>,
    pub warnings: Vec<String>,
    pub new_content: Option<String>,
}

pub fn init(scope: Scope, project: &Path, our_cmd: &str, dry_run: bool) -> Result<Plan> {
    let path = settings_path(scope, project);
    let current = read_opt(&path)?;
    let mut value = parse_settings(current.as_deref(), &path)?;
    let report = settings::install(&mut value, our_cmd, scope == Scope::Global)?;
    let mut warnings = report.warnings;
    if scope == Scope::Project {
        let global = settings_path(Scope::Global, project);
        if let Ok(Some(text)) = read_opt(&global) {
            if let Ok(g) = serde_json::from_str::<Value>(&text) {
                if settings::bash_pre_hooks(&g)
                    .iter()
                    .any(|c| settings::is_rtk_hook(c))
                {
                    warnings.push(format!(
                        "{} also runs `rtk hook claude` on Bash. Both hooks run in parallel and the last to \
                         finish sets the command; rma's result includes RTK's rewrite, so output stays correct, \
                         but caching only applies when rma finishes last. Use `rma init --global` for deterministic behaviour.",
                        global.display()
                    ));
                }
            }
        }
    }
    if report.changes.is_empty() {
        return Ok(Plan {
            path,
            changes: vec![],
            warnings,
            new_content: None,
        });
    }
    let new_content = render(&value)?;
    if !dry_run {
        commit(&path, current, &new_content, report.narrowed, vec![])?;
    }
    Ok(Plan {
        path,
        changes: report.changes,
        warnings,
        new_content: Some(new_content),
    })
}

/// Write `new_content` and record it in the install state, keeping the first original
/// bytes and adding to what we changed, so uninstall can undo all of it.
fn commit(
    path: &Path,
    current: Option<String>,
    new_content: &str,
    narrowed: Vec<Narrowing>,
    allowed: Vec<String>,
) -> Result<()> {
    let sp = state_path(path);
    let prev: Option<InstallState> = read_opt(&sp)?.and_then(|t| serde_json::from_str(&t).ok());
    let mut state = match prev {
        Some(p) => InstallState {
            written: new_content.to_string(),
            ..p
        },
        None => InstallState {
            settings_path: path.to_path_buf(),
            original: current,
            written: new_content.to_string(),
            narrowed: vec![],
            allowed: vec![],
        },
    };
    state.narrowed.extend(narrowed);
    state.allowed.extend(allowed);
    write_atomic(path, new_content)?;
    std::fs::create_dir_all(rma_core::paths::backups_dir())?;
    std::fs::write(&sp, serde_json::to_string_pretty(&state)?)?;
    Ok(())
}

/// Add [`settings::READ_ONLY_ALLOW`] to the global settings' `permissions.allow`.
pub fn allow_reads(project: &Path, dry_run: bool) -> Result<Plan> {
    let path = settings_path(Scope::Global, project);
    let current = read_opt(&path)?;
    let mut value = parse_settings(current.as_deref(), &path)?;
    let added = settings::add_allow(&mut value, settings::READ_ONLY_ALLOW)?;
    let changes: Vec<String> = added.iter().map(|r| format!("allow {r}")).collect();
    if added.is_empty() {
        return Ok(Plan {
            path,
            changes,
            warnings: vec![],
            new_content: None,
        });
    }
    let new_content = render(&value)?;
    if !dry_run {
        commit(&path, current, &new_content, vec![], added)?;
    }
    Ok(Plan {
        path,
        changes,
        warnings: vec![],
        new_content: Some(new_content),
    })
}

pub fn uninstall(scope: Scope, project: &Path, dry_run: bool) -> Result<Plan> {
    let path = settings_path(scope, project);
    let sp = state_path(&path);
    let state: Option<InstallState> = read_opt(&sp)?
        .map(|t| serde_json::from_str(&t))
        .transpose()
        .context("corrupt install state")?;
    let current = read_opt(&path)?;
    let mut warnings = vec![];

    let (changes, new_content): (Vec<String>, Option<Option<String>>) = match (&state, &current) {
        (Some(st), Some(cur)) if *cur == st.written => (
            vec![match &st.original {
                Some(_) => format!("restore {} byte-for-byte from backup", path.display()),
                None => format!("remove {} (it did not exist before init)", path.display()),
            }],
            Some(st.original.clone()),
        ),
        (_, None) => {
            if state.is_none() {
                bail!(
                    "{} does not exist and rma has no record of installing there",
                    path.display()
                );
            }
            warnings.push(format!(
                "{} no longer exists; nothing to restore",
                path.display()
            ));
            (vec![], None)
        }
        (st, Some(cur)) => {
            if st.is_some() {
                warnings.push(format!(
                    "{} changed since init; removing only rma's entries (your edits are kept)",
                    path.display()
                ));
            }
            let mut value = parse_settings(Some(cur), &path)?;
            let narrowed = st.as_ref().map(|s| s.narrowed.as_slice()).unwrap_or(&[]);
            let mut changes = settings::uninstall(&mut value, narrowed)?;
            if let Some(st) = st {
                changes.extend(settings::remove_allow(&mut value, &st.allowed));
            }
            if changes.is_empty() {
                (vec![], None)
            } else {
                (changes, Some(Some(render(&value)?)))
            }
        }
    };

    if !dry_run {
        match &new_content {
            Some(Some(text)) => write_atomic(&path, text)?,
            Some(None) => std::fs::remove_file(&path)?,
            None => {}
        }
        if state.is_some() {
            let _ = std::fs::remove_file(&sp);
        }
    }
    Ok(Plan {
        path,
        changes,
        warnings,
        new_content: new_content.flatten(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests share process-wide env vars (`RMA_HOME`, `CLAUDE_CONFIG_DIR`): serialize them.
    static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct Env {
        _guard: std::sync::MutexGuard<'static, ()>,
        dir: tempfile::TempDir,
    }

    fn env() -> Env {
        let guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        // SAFETY-free: edition 2021 set_var; guarded by the mutex above.
        std::env::set_var("RMA_HOME", dir.path().join("rma"));
        std::env::set_var("CLAUDE_CONFIG_DIR", dir.path().join("claude"));
        Env { _guard: guard, dir }
    }

    const ORIGINAL: &str = "{\n    \"model\": \"opus\",\n    \"hooks\": {\"PreToolUse\": [{\"matcher\": \"Bash|Read\", \"hooks\": [{\"type\": \"command\", \"command\": \"rtk hook claude\"}]}]}\n}\n";

    #[test]
    fn allow_reads_round_trip_byte_exact_and_surgical() {
        let e = env();
        let global = e.dir.path().join("claude/settings.json");
        std::fs::create_dir_all(global.parent().unwrap()).unwrap();
        std::fs::write(&global, ORIGINAL).unwrap();
        init(Scope::Global, e.dir.path(), "/b/rma hook claude", false).unwrap();

        let dry = allow_reads(e.dir.path(), true).unwrap();
        assert_eq!(dry.changes.len(), settings::READ_ONLY_ALLOW.len());
        assert!(!std::fs::read_to_string(&global)
            .unwrap()
            .contains("Bash(rg *)"));

        allow_reads(e.dir.path(), false).unwrap();
        assert!(std::fs::read_to_string(&global)
            .unwrap()
            .contains("Bash(rg *)"));
        assert!(allow_reads(e.dir.path(), false).unwrap().changes.is_empty());

        // Untouched since: byte-exact restore.
        uninstall(Scope::Global, e.dir.path(), false).unwrap();
        assert_eq!(std::fs::read_to_string(&global).unwrap(), ORIGINAL);

        // Edited since (the user allowed something): only our rules and hook go.
        init(Scope::Global, e.dir.path(), "/b/rma hook claude", false).unwrap();
        allow_reads(e.dir.path(), false).unwrap();
        let mut v: Value =
            serde_json::from_str(&std::fs::read_to_string(&global).unwrap()).unwrap();
        v["permissions"]["allow"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!("Bash(make *)"));
        std::fs::write(&global, render(&v).unwrap()).unwrap();
        let plan = uninstall(Scope::Global, e.dir.path(), false).unwrap();
        assert!(plan
            .changes
            .iter()
            .any(|c| c == "remove allow rule Bash(rg *)"));
        let after: Value =
            serde_json::from_str(&std::fs::read_to_string(&global).unwrap()).unwrap();
        assert_eq!(
            after["permissions"]["allow"],
            serde_json::json!(["Bash(make *)"])
        );
        assert_eq!(after["model"], "opus");
    }

    #[test]
    fn global_round_trip_is_byte_exact() {
        let e = env();
        let global = e.dir.path().join("claude/settings.json");
        std::fs::create_dir_all(global.parent().unwrap()).unwrap();
        std::fs::write(&global, ORIGINAL).unwrap();

        let dry = init(Scope::Global, e.dir.path(), "/b/rma hook claude", true).unwrap();
        assert!(!dry.changes.is_empty());
        assert_eq!(
            std::fs::read_to_string(&global).unwrap(),
            ORIGINAL,
            "dry-run wrote"
        );

        init(Scope::Global, e.dir.path(), "/b/rma hook claude", false).unwrap();
        let installed = std::fs::read_to_string(&global).unwrap();
        assert!(installed.contains("/b/rma hook claude"));
        assert!(installed.contains("\"Read\""));

        // Second init is a no-op.
        let again = init(Scope::Global, e.dir.path(), "/b/rma hook claude", false).unwrap();
        assert!(again.changes.is_empty());

        uninstall(Scope::Global, e.dir.path(), false).unwrap();
        assert_eq!(std::fs::read_to_string(&global).unwrap(), ORIGINAL);
    }

    #[test]
    fn project_install_creates_and_uninstall_removes_file() {
        let e = env();
        let project = e.dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let plan = init(Scope::Project, &project, "/b/rma hook claude", false).unwrap();
        assert_eq!(plan.path, project.join(".claude/settings.local.json"));
        assert!(plan.path.exists());
        uninstall(Scope::Project, &project, false).unwrap();
        assert!(!plan.path.exists());
    }

    #[test]
    fn edited_file_gets_surgical_uninstall() {
        let e = env();
        let global = e.dir.path().join("claude/settings.json");
        std::fs::create_dir_all(global.parent().unwrap()).unwrap();
        std::fs::write(&global, ORIGINAL).unwrap();
        init(Scope::Global, e.dir.path(), "/b/rma hook claude", false).unwrap();
        let edited = std::fs::read_to_string(&global)
            .unwrap()
            .replace("\"opus\"", "\"sonnet\"");
        std::fs::write(&global, &edited).unwrap();

        let plan = uninstall(Scope::Global, e.dir.path(), false).unwrap();
        assert!(!plan.warnings.is_empty());
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&global).unwrap()).unwrap();
        assert_eq!(v["model"], "sonnet");
        assert_eq!(v["hooks"]["PreToolUse"][0]["matcher"], "Bash|Read");
        assert_eq!(
            settings::bash_pre_hooks(&v),
            vec!["rtk hook claude".to_string()]
        );
    }

    #[test]
    fn invalid_json_is_refused() {
        let e = env();
        let global = e.dir.path().join("claude/settings.json");
        std::fs::create_dir_all(global.parent().unwrap()).unwrap();
        std::fs::write(&global, "{ not json").unwrap();
        assert!(init(Scope::Global, e.dir.path(), "/b/rma hook claude", false).is_err());
        assert_eq!(std::fs::read_to_string(&global).unwrap(), "{ not json");
    }

    #[test]
    fn project_warns_about_global_rtk_race() {
        let e = env();
        let global = e.dir.path().join("claude/settings.json");
        std::fs::create_dir_all(global.parent().unwrap()).unwrap();
        std::fs::write(&global, ORIGINAL).unwrap();
        let plan = init(Scope::Project, e.dir.path(), "/b/rma hook claude", true).unwrap();
        assert!(plan.warnings.iter().any(|w| w.contains("parallel")));
    }
}
