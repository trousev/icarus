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
    if let Some(position) = args.iter().position(|arg| arg == "import") {
        let mut rest = args[..position].to_vec();
        rest.extend_from_slice(&args[position + 1..]);
        return import_command(&rest, embedded).await;
    }
    App::new(Config::from_env(embedded)?).await?.serve().await
}

async fn import_command(args: &[String], embedded: bool) -> anyhow::Result<()> {
    let mut from: Option<String> = None;
    let mut dry_run = false;
    let mut backup = true;
    let mut json_out = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--dry-run" => dry_run = true,
            "--no-backup" => backup = false,
            "--json" => json_out = true,
            "--from" => {
                index += 1;
                from = args.get(index).cloned();
            }
            "--embedded" => {}
            "-h" | "--help" => {
                println!(
                    "Usage: icarus import <export-dir> [--dry-run] [--no-backup] [--json] [--embedded]\n\
                     or:    icarus import --from <export-dir> [same flags]"
                );
                return Ok(());
            }
            other if !other.starts_with('-') && from.is_none() => {
                from = Some(other.to_owned());
            }
            other => anyhow::bail!("unknown import argument: {other}"),
        }
        index += 1;
    }
    let dir = std::path::PathBuf::from(
        from.ok_or_else(|| anyhow::anyhow!("import needs an export directory (see --help)"))?,
    );
    if dry_run {
        let report = icarus::import::dry_run(&dir)?;
        if json_out {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            println!("Dry run: {}", dir.display());
            println!(
                "Format: {} v{} (exported {})",
                report.format, report.version, report.exported_at
            );
            println!(
                "Source counts: {}",
                serde_json::to_string(&report.source_counts)?
            );
            println!("Unsupported items: {}", report.unsupported.len());
            for item in &report.unsupported {
                println!("- [{}] {}: {}", item.kind, item.source, item.reason);
            }
            for note in &report.notes {
                println!("note: {note}");
            }
        }
        return Ok(());
    }
    let config = Config::from_env(embedded)?;
    let app = App::new(config.clone()).await?;
    let engine = std::sync::Arc::new(icarus::plugin_engine::Service::new(
        app.db.clone(),
        config.clone(),
        app.keys.clone(),
    ));
    let host = icarus_plugin_host::Host::new(app.db.clone(), engine, icarus_pluginset::install())?;
    host.start().await?;
    let result = icarus::import::run(
        &app.db,
        &config,
        &app.keys,
        &host,
        &dir,
        icarus::import::RunOptions { backup },
    )
    .await;
    drop(host);
    let shutdown = app.shutdown().await;
    let report = result?;
    shutdown?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("Import: {}", report.source);
        if let Some(backup) = &report.backup {
            println!("Backup: {backup}");
        }
        println!("Imported: {}", serde_json::to_string(&report.imported)?);
        println!(
            "Skipped (checkpoint): {}",
            serde_json::to_string(&report.skipped)?
        );
        println!("Unsupported: {}", report.unsupported.len());
        for item in &report.unsupported {
            println!("- [{}] {}: {}", item.kind, item.source, item.reason);
        }
        for note in &report.notes {
            println!("note: {note}");
        }
        for warning in &report.warnings {
            println!("warning: {warning}");
        }
        for error in &report.errors {
            eprintln!("error: {error}");
        }
        for check in &report.verification {
            println!(
                "verify {}: source {} destination {} {}",
                check.entity,
                check.source,
                check.destination,
                if check.ok { "ok" } else { "MISMATCH" }
            );
        }
    }
    if !report.errors.is_empty() || report.verification.iter().any(|check| !check.ok) {
        anyhow::bail!("import finished with errors or verification mismatches");
    }
    Ok(())
}
