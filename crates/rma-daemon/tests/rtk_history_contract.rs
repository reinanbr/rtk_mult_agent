//! Contract with RTK's tracking database: `rtk_history::read_rows` reads `timestamp`,
//! `original_cmd`, `project_path`, `input_tokens`, `output_tokens` and `saved_tokens` from
//! table `commands`, honouring `RTK_DB_PATH`. A real `rtk git status` must produce a row
//! `read_rows` finds. Watch rtk-ai/rtk#4909, #4375, #2615 (creation, opt-out, retention).
//! Skipped when `rtk` is not on PATH.
//!
//! Verified against rtk 1.3.0.

use rma_daemon::rtk_history::read_rows;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[test]
fn rtk_records_a_row_read_rows_can_find() {
    if !Command::new("rtk")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        assert!(
            std::env::var_os("RMA_REQUIRE_RTK").is_none(),
            "RMA_REQUIRE_RTK is set but `rtk` is not on PATH"
        );
        eprintln!("SKIP: `rtk` not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("proj");
    std::fs::create_dir(&proj).unwrap();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(&proj)
        .status()
        .unwrap()
        .success());
    let db = dir.path().join("history.db");
    let from = now_ms();
    let out = Command::new("rtk")
        .args(["git", "status"])
        .current_dir(&proj)
        .env("RTK_DB_PATH", &db)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let to = now_ms();
    assert!(db.exists(), "RTK_DB_PATH honoured");

    // RTK records its canonical cwd; rma looks both forms up.
    let cwd = proj.to_string_lossy().into_owned();
    let rows = read_rows(&db, &[cwd], from - 1000, to + 1000).expect("columns rma reads exist");
    let row = rows
        .iter()
        .find(|r| r.original_cmd == "git status")
        .unwrap_or_else(|| panic!("no `git status` row: {rows:?}"));
    assert_eq!(
        Some(Path::new(&row.project_path)),
        proj.canonicalize().ok().as_deref()
    );
    assert!(row.input_tokens >= row.output_tokens, "{row:?}");
    assert_eq!(
        row.saved_tokens,
        row.input_tokens - row.output_tokens,
        "{row:?}"
    );
}
