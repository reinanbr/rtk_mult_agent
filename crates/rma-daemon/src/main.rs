//! `rmad` — the rtk_mult_agent daemon. Normally started on demand by the hook or by
//! `rtk_mult_agent daemon start`; logs to `<data dir>/rmad.log` (filter with `RMA_LOG`).

use anyhow::Result;
use rma_daemon::{serve, DaemonOptions, ServeOutcome};
use std::sync::Mutex;

fn main() -> Result<()> {
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!("rmad {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let cfg = rma_core::Config::load_or_default();
    let log_path = rma_core::paths::log_file();
    if let Some(dir) = log_path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("RMA_LOG")
                .unwrap_or_else(|_| "info".into()),
        )
        .with_ansi(false)
        .with_writer(Mutex::new(log))
        .init();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    // Started detached, so stderr goes nowhere: fatal errors must reach the log.
    match rt.block_on(serve(DaemonOptions::from_config(&cfg))) {
        Ok(ServeOutcome::Stopped) => Ok(()),
        Ok(ServeOutcome::AlreadyRunning) => {
            tracing::debug!("another rmad is running");
            Ok(())
        }
        Err(e) => {
            tracing::error!("rmad failed: {e:#}");
            Err(e)
        }
    }
}
