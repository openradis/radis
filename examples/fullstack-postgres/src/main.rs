//! Run the RADIS durability slice.
//!
//! ```sh
//! docker compose -f examples/fullstack-postgres/docker-compose.yml up -d
//! DATABASE_URL=postgres://radis:radis@127.0.0.1:5432/radis \
//!   cargo run -p fullstack-postgres -- --edge-token demo-secret --admin-control
//! ```
//!
//! See `examples/fullstack-postgres/README.md`.

#![forbid(unsafe_code)]

use clap::Parser;
use fullstack_postgres::config::{Cli, Config};
use fullstack_postgres::{BoxError, start};

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    let cli = Cli::parse();
    let config = match Config::try_from(cli) {
        Ok(config) => config,
        Err(message) => {
            eprintln!("fullstack-postgres: {message}");
            std::process::exit(1);
        }
    };

    let relay_note = match &config.relay {
        Some(startup) if startup.start_paused => format!(
            "paused (resume with POST /admin/relay/resume) → {}",
            startup.config.invalidate_url
        ),
        Some(startup) => format!("running → {}", startup.config.invalidate_url),
        None => "not running in this process (--no-relay)".to_owned(),
    };
    let admin_note = if config.admin_control {
        "mounted"
    } else {
        "not mounted (--admin-control)"
    };

    let app = start(config).await?;

    println!("fullstack-postgres listening on http://{}", app.addr);
    println!();
    println!("routes:");
    println!("  GET  /                     article index   (public, shared 60s, articles:index)");
    println!("  GET  /article/{{id}}         one article     (browser 15s / shared 60s)");
    println!("  GET  /article/{{id}}/edit    edit form       (no_store)");
    println!("  POST /article/{{id}}/edit    THE TRANSACTION (no_store, no piggyback header)");
    println!("  GET  /healthz              readiness       (no_store)");
    println!("  admin relay switch:        {admin_note}");
    println!();
    println!("relay: {relay_note}");
    println!();
    println!("the invariant, in one query:");
    println!(
        "  SELECT a.id, a.title, o.id AS intent, o.groups, o.delivered_at \
FROM articles a LEFT JOIN radis_outbox o ON true ORDER BY o.id DESC LIMIT 5;"
    );

    tokio::signal::ctrl_c().await?;
    println!("\nshutting down");
    Ok(())
}
