//! F7 session checkpoint: keep a copy of the session transcript (and subagent
//! transcripts) inside the project, so a crashed or closed agent can be resumed instead
//! of restarting from zero.
//!
//! Zero token cost by construction: these hooks only copy files and print nothing, so
//! nothing reaches the model. Resuming is Claude Code's own `claude --resume <id>`; we
//! only make sure the transcript it needs still exists (`rma restore`).
//!
//! Transcripts can contain secrets and private data: the checkpoint dir gets a
//! `.gitignore` with `*` so it is never committed by accident.

use rma_core::HookPayload;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Manifest {
    pub session_id: String,
    pub project_dir: String,
    /// Where Claude Code keeps the transcript (restore target).
    pub transcript_source: String,
    pub transcript_bytes: u64,
    pub subagents: Vec<String>,
    pub git_head: Option<String>,
    pub last_event: String,
    pub updated_ms: i64,
}

/// Project dir: `$CLAUDE_PROJECT_DIR` (set by Claude Code for hooks), else the repo root
/// of `cwd`, else `cwd`. Stable even if the agent `cd`s around.
pub fn project_dir(p: &HookPayload) -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("CLAUDE_PROJECT_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    let cwd = PathBuf::from(p.cwd.as_deref()?);
    Some(rma_core::cachekey::find_repo_root_fast(&cwd).unwrap_or(cwd))
}

pub fn checkpoint_dir(project: &Path, rel: &str) -> PathBuf {
    project.join(rel)
}

/// Copy `src` to `dst`, appending only the new tail when `dst` is a prefix (transcripts
/// are append-only JSONL); full copy otherwise. Returns the new size.
pub fn sync_file(src: &Path, dst: &Path) -> std::io::Result<u64> {
    let src_len = fs::metadata(src)?.len();
    let dst_len = fs::metadata(dst).map(|m| m.len()).unwrap_or(0);
    if dst_len == src_len && dst_len > 0 {
        return Ok(src_len);
    }
    if dst_len > 0 && dst_len < src_len && same_prefix(src, dst, dst_len)? {
        let mut s = File::open(src)?;
        s.seek(SeekFrom::Start(dst_len))?;
        let mut d = OpenOptions::new().append(true).open(dst)?;
        std::io::copy(&mut s, &mut d)?;
        d.flush()?;
        return Ok(src_len);
    }
    // Write to a temp file then rename, so a crash mid-copy never leaves a broken copy.
    let tmp = dst.with_extension("jsonl.tmp");
    fs::copy(src, &tmp)?;
    fs::rename(&tmp, dst)?;
    Ok(src_len)
}

/// Compare the last 4 KiB before `len` (cheap check that `dst` is still a prefix).
fn same_prefix(src: &Path, dst: &Path, len: u64) -> std::io::Result<bool> {
    let n = len.min(4096);
    let read_at = |p: &Path| -> std::io::Result<Vec<u8>> {
        let mut f = File::open(p)?;
        f.seek(SeekFrom::Start(len - n))?;
        let mut b = vec![0; n as usize];
        f.read_exact(&mut b)?;
        Ok(b)
    };
    Ok(read_at(src)? == read_at(dst)?)
}

fn git_head(project: &Path) -> Option<String> {
    let head = fs::read_to_string(project.join(".git/HEAD")).ok()?;
    Some(head.trim().trim_start_matches("ref: ").to_string())
}

fn ensure_dir(dir: &Path) -> std::io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)?;
    // Ignore everything under the checkpoint root (it holds transcripts).
    let root = dir
        .ancestors()
        .find(|a| a.file_name().is_some_and(|n| n == ".rma"))
        .unwrap_or(dir);
    let gi = root.join(".gitignore");
    if !gi.exists() {
        fs::write(
            gi,
            "# rtk_mult_agent session checkpoints: may contain secrets, never commit.\n*\n",
        )?;
    }
    Ok(())
}

fn safe_name(s: &str) -> Option<&str> {
    (!s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
    .then_some(s)
}

/// Copy what this event makes available. Best effort; errors are returned for tests and
/// ignored by the hook.
pub fn on_event(p: &HookPayload, rel_dir: &str, now_ms: i64) -> std::io::Result<Option<PathBuf>> {
    let (Some(session), Some(project)) =
        (p.session_id.as_deref().and_then(safe_name), project_dir(p))
    else {
        return Ok(None);
    };
    let dir = checkpoint_dir(&project, rel_dir);
    ensure_dir(&dir)?;
    let manifest_path = dir.join(format!("{session}.json"));
    let mut m: Manifest = fs::read(&manifest_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    m.session_id = session.to_string();
    m.project_dir = project.display().to_string();

    if let Some(src) = p
        .transcript_path
        .as_deref()
        .filter(|s| Path::new(s).is_file())
    {
        m.transcript_bytes = sync_file(Path::new(src), &dir.join(format!("{session}.jsonl")))?;
        m.transcript_source = src.to_string();
    }
    if let (Some(src), Some(agent)) = (
        p.agent_transcript_path
            .as_deref()
            .filter(|s| Path::new(s).is_file()),
        p.agent_id.as_deref().and_then(safe_name),
    ) {
        let sub = dir.join(session).join("subagents");
        fs::create_dir_all(&sub)?;
        sync_file(Path::new(src), &sub.join(format!("agent-{agent}.jsonl")))?;
        if !m.subagents.iter().any(|a| a == agent) {
            m.subagents.push(agent.to_string());
        }
    }
    m.git_head = git_head(&project);
    m.last_event = p.event().to_string();
    m.updated_ms = now_ms;
    let tmp = manifest_path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(&m)?)?;
    fs::rename(&tmp, &manifest_path)?;
    Ok(Some(manifest_path))
}

/// Checkpoints in `dir`, newest first.
pub fn list(dir: &Path) -> Vec<Manifest> {
    let mut v: Vec<Manifest> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice(&fs::read(e.path()).ok()?).ok())
        .collect();
    v.sort_by_key(|m| std::cmp::Reverse(m.updated_ms));
    v
}

#[derive(Debug, PartialEq)]
pub enum Restore {
    /// Claude Code's transcript is present and at least as long as our copy.
    AlreadyPresent,
    Restored {
        to: PathBuf,
        subagents: usize,
    },
}

/// Put the checkpointed transcript back where Claude Code looks for it, if it's missing
/// or shorter than the checkpoint. Never overwrites a longer original.
pub fn restore(dir: &Path, m: &Manifest) -> std::io::Result<Restore> {
    let session = safe_name(&m.session_id)
        .ok_or_else(|| std::io::Error::other("bad session id in manifest"))?;
    let ours = dir.join(format!("{session}.jsonl"));
    let to = PathBuf::from(&m.transcript_source);
    if to.as_os_str().is_empty() {
        return Err(std::io::Error::other("manifest has no transcript source"));
    }
    let ours_len = fs::metadata(&ours)?.len();
    let theirs_len = fs::metadata(&to).map(|x| x.len()).unwrap_or(0);
    let mut subagents = 0;
    if theirs_len >= ours_len {
        return Ok(Restore::AlreadyPresent);
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = to.with_extension("jsonl.rma-restore");
    fs::copy(&ours, &tmp)?;
    fs::rename(&tmp, &to)?;
    // Subagent transcripts live in `<transcript without .jsonl>/subagents/`.
    let sub_src = dir.join(session).join("subagents");
    if let (Ok(entries), Some(stem)) = (fs::read_dir(&sub_src), to.file_stem()) {
        let sub_dst = to.with_file_name(stem).join("subagents");
        fs::create_dir_all(&sub_dst)?;
        for e in entries.flatten() {
            let dst = sub_dst.join(e.file_name());
            if !dst.exists() {
                fs::copy(e.path(), dst)?;
                subagents += 1;
            }
        }
    }
    Ok(Restore::Restored { to, subagents })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(cwd: &Path, transcript: &Path, event: &str) -> HookPayload {
        HookPayload::parse(
            serde_json::json!({
                "session_id": "abc-123",
                "hook_event_name": event,
                "cwd": cwd,
                "transcript_path": transcript,
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap()
    }

    #[test]
    fn sync_appends_tail_and_recopies_on_divergence() {
        let d = tempfile::tempdir().unwrap();
        let (src, dst) = (d.path().join("s"), d.path().join("d"));
        fs::write(&src, "line1\n").unwrap();
        assert_eq!(sync_file(&src, &dst).unwrap(), 6);
        fs::write(&src, "line1\nline2\n").unwrap();
        sync_file(&src, &dst).unwrap();
        assert_eq!(fs::read_to_string(&dst).unwrap(), "line1\nline2\n");
        fs::write(&src, "other content\n").unwrap();
        sync_file(&src, &dst).unwrap();
        assert_eq!(fs::read_to_string(&dst).unwrap(), "other content\n");
    }

    #[test]
    fn checkpoint_list_and_restore_round_trip() {
        std::env::remove_var("CLAUDE_PROJECT_DIR");
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        fs::create_dir(project.path().join(".git")).unwrap();
        fs::write(project.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(project.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let transcript = home.path().join("projects/x/abc-123.jsonl");
        fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        fs::write(&transcript, "{\"a\":1}\n").unwrap();

        let sub_cwd = project.path().join("src");
        fs::create_dir(&sub_cwd).unwrap();
        let m = on_event(&payload(&sub_cwd, &transcript, "Stop"), ".rma/sessions", 5)
            .unwrap()
            .unwrap();
        assert!(
            m.starts_with(project.path().join(".rma/sessions")),
            "repo root, not cwd"
        );
        assert_eq!(
            fs::read_to_string(project.path().join(".rma/.gitignore"))
                .unwrap()
                .lines()
                .last(),
            Some("*")
        );

        let dir = project.path().join(".rma/sessions");
        let all = list(&dir);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].git_head.as_deref(), Some("refs/heads/main"));
        assert_eq!(all[0].last_event, "Stop");

        assert_eq!(restore(&dir, &all[0]).unwrap(), Restore::AlreadyPresent);
        fs::remove_file(&transcript).unwrap(); // Claude Code lost it.
        assert!(matches!(
            restore(&dir, &all[0]).unwrap(),
            Restore::Restored { .. }
        ));
        assert_eq!(fs::read_to_string(&transcript).unwrap(), "{\"a\":1}\n");
    }

    #[test]
    fn unsafe_session_ids_are_ignored() {
        let d = tempfile::tempdir().unwrap();
        let p = HookPayload::parse(
            serde_json::json!({"session_id": "../../etc", "cwd": d.path(), "hook_event_name": "Stop"})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        assert_eq!(on_event(&p, ".rma/sessions", 0).unwrap(), None);
    }
}
