use icarus::{App, config::Config};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `--embedded` starts PostgreSQL from the bundled binaries; without it DATABASE_URL is needed.
    let embedded = args.iter().any(|arg| arg == "--embedded");
    App::new(Config::from_env(embedded)?).await?.serve().await
}
