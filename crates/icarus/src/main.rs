use icarus::{App, config::Config};
use tracing_subscriber::EnvFilter;

fn main() -> anyhow::Result<()> {
    // tailscale-rs refuses to start without this acknowledgement; set it before any thread
    // exists so the process environment is never mutated concurrently.
    // SAFETY: `main` has not started the runtime or spawned any worker yet.
    unsafe {
        std::env::set_var("TS_RS_EXPERIMENT", "this_is_unstable_software");
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async {
            tracing_subscriber::fmt()
                .with_env_filter(
                    EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
                )
                .init();
            let args: Vec<String> = std::env::args().skip(1).collect();
            // `--embedded` starts PostgreSQL from the bundled binaries; without it DATABASE_URL is needed.
            let embedded = args.iter().any(|arg| arg == "--embedded");
            App::new(Config::from_env(embedded)?).await?.serve().await
        })
}
