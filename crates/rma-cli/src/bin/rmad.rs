//! `rmad`, the rtk_mult_agent daemon.

fn main() -> anyhow::Result<()> {
    rma_daemon::main_entry()
}
