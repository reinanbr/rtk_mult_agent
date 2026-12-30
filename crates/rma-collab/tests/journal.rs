use rma_collab::{message::Draft, Kind, Store};
use std::{fs::OpenOptions, io::Write};

#[test]
fn independent_writers_deduplicate_and_recover_partial_tail() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let db = Store::create(
        root.path(),
        "test",
        Default::default(),
        vec!["one".into()],
        None,
    )?;
    let id = db.id();
    let _lock = db.engine_lock()?;
    assert!(Store::open(root.path(), id)?.engine_lock().is_err());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let path = root.path();
            scope.spawn(move || {
                let writer = Store::open(path, id).unwrap();
                for n in 0..10 {
                    let mut draft = Draft::new("one", vec!["user".into()], Kind::Answer, "answer");
                    draft.dedup_key = Some(format!("answer-{n}"));
                    writer.post(draft).unwrap();
                }
            });
        }
    });
    let before = db.messages()?;
    assert_eq!(before.len(), 10);
    for (n, m) in before.iter().enumerate() {
        assert_eq!(m.seq() as usize, n + 1);
    }
    let file = db.dir().join("messages.jsonl");
    OpenOptions::new()
        .append(true)
        .open(file)?
        .write_all(b"{\"id\":")?;
    let writer = Store::open(root.path(), id)?;
    assert_eq!(writer.messages()?, before);
    writer.post(Draft::new(
        "user",
        vec!["one".into()],
        Kind::UserMessage,
        "again",
    ))?;
    assert_eq!(db.messages()?.len(), 11);
    let checkpoint = db.checkpoint(Some("safe"))?;
    let fork = db.restore(root.path(), &checkpoint)?;
    assert!(fork
        .messages()?
        .iter()
        .all(|m| m.conversation_id == fork.id()));
    assert_eq!(db.messages()?[0].conversation_id, id);
    Ok(())
}

#[cfg(unix)]
#[test]
fn timeout_and_cancel_providers_with_blocked_stdin() {
    use rma_collab::adapter::{Adapter, AdapterError, CommandLine, Turn};
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        time::Duration,
    };
    let dir = tempfile::tempdir().unwrap();
    let provider = CommandLine(rma_core::config::CollabAgentConfig {
        command: vec!["/bin/sh".into(), "-c".into(), "sleep 10 & wait".into()],
        ..Default::default()
    });
    let mut turn = Turn {
        allow: vec![],
        read_only: false,
        asks: None,
        network: false,
        system: String::new(),
        prompt: "x".repeat(200_000),
        session: None,
        cwd: dir.path().to_owned(),
        timeout: Duration::from_millis(50),
        choice: Default::default(),
        tmp: None,
        started: Default::default(),
    };
    let cancel = AtomicBool::new(false);
    assert!(matches!(
        provider.run(&turn, &cancel),
        Err(AdapterError::TimedOut(_))
    ));
    turn.timeout = Duration::from_secs(5);
    std::thread::scope(|scope| {
        let handle = scope.spawn(|| provider.run(&turn, &cancel));
        std::thread::sleep(Duration::from_millis(50));
        cancel.store(true, Ordering::Release);
        assert_eq!(handle.join().unwrap(), Err(AdapterError::Cancelled));
    });
}

/// A child being started by another thread holds a copy of our lock file until its `exec`.
#[cfg(unix)]
#[test]
fn a_released_conversation_can_be_opened_again_at_once() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let root = tempfile::tempdir().unwrap();
    let db = Store::create(root.path(), "", Default::default(), vec![], None).unwrap();
    let stop = AtomicBool::new(false);
    let failed = std::thread::scope(|s| {
        for _ in 0..2 {
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let _ = std::process::Command::new("true").status();
                }
            });
        }
        let failed = (0..3000).filter(|_| db.engine_lock().is_err()).count();
        stop.store(true, Ordering::Relaxed);
        failed
    });
    assert_eq!(failed, 0);
}

/// Codex leaves empty folders of its sandbox in the project when it is interrupted.
#[cfg(unix)]
#[test]
fn an_interrupted_codex_leaves_no_folders_behind() {
    use rma_collab::adapter::{Adapter, AdapterError, CodexCli, Turn};
    use std::os::unix::fs::PermissionsExt;
    let bin = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let exe = bin.path().join("codex");
    std::fs::write(
        &exe,
        "#!/bin/sh\nmkdir .git .agents .codex; echo mine > .codex/file; sleep 10\n",
    )
    .unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::create_dir(dir.path().join(".aws")).unwrap();
    let codex = CodexCli(rma_core::config::CollabAgentConfig {
        binary: exe.display().to_string(),
        ..Default::default()
    });
    let turn = Turn {
        allow: vec![],
        read_only: false,
        asks: None,
        network: false,
        system: String::new(),
        prompt: String::new(),
        session: None,
        cwd: dir.path().to_owned(),
        timeout: std::time::Duration::from_millis(400),
        choice: Default::default(),
        tmp: None,
        started: Default::default(),
    };
    let r = codex.run(&turn, &std::sync::atomic::AtomicBool::new(false));
    assert!(matches!(r, Err(AdapterError::TimedOut(_))), "{r:?}");
    let has = |n: &str| dir.path().join(n).exists();
    assert!(!has(".git") && !has(".agents"));
    assert!(has(".codex") && has(".aws"), "not empty, or there before");
}
