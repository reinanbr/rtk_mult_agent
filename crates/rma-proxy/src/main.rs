//! `rma-proxy [--listen ADDR] [--upstream URL]`: run the phase-2 proxy in the foreground.
//! `rma proxy start|stop|status|env` manages it.

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("RMA_LOG")
                .unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let mut cfg = rma_core::Config::load()?;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--listen" => cfg.proxy.listen = args.next().unwrap_or_default(),
            "--upstream" => cfg.proxy.upstream = args.next().unwrap_or_default(),
            "-h" | "--help" => {
                println!("usage: rma-proxy [--listen 127.0.0.1:8788] [--upstream URL]");
                return Ok(());
            }
            "-V" | "--version" => {
                println!("rma-proxy {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            other => anyhow::bail!("unknown argument {other:?}"),
        }
    }
    let addr = rma_proxy::check_listen(&cfg.proxy.listen)?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let listener = tokio::net::TcpListener::bind(addr).await?;
        eprintln!(
            "rma-proxy listening on http://{} → {}",
            listener.local_addr()?,
            cfg.proxy.upstream
        );
        rma_proxy::serve(listener, cfg).await
    })
}
