//! **RADIS durability slice** — if application state commits, the delivery
//! invalidation intent commits with it.
//!
//! A server-rendered article site (Axum + SQLx + Postgres + Askama) whose
//! only interesting property is what happens when an article is edited:
//!
//! ```text
//!   POST /article/7/edit
//!        │
//!        ▼
//!   ┌─ BEGIN ─────────────────────────────────────────┐
//!   │  UPDATE articles SET title, body WHERE id = 7   │  application state
//!   │  INSERT radis_outbox (groups)                   │  delivery intent
//!   │      groups = {'article:7','articles:index'}    │
//!   └─ COMMIT ────────────────────────────────────────┘
//!        │                    both, or neither
//!        ▼
//!   303 → /article/7           (no network call has happened yet)
//!
//!   ── later, in this process or a restarted one ─────────────────────
//!
//!   relay ── SELECT oldest pending row
//!         ── POST /.well-known/radis/invalidate   (delivery-profile §5)
//!              Cache-Group-Invalidation: "article:7", "articles:index"
//!         ── 204 ──▶ UPDATE radis_outbox SET delivered_at = now()
//! ```
//!
//! The line marked *both, or neither* is the transaction boundary: a commit
//! records the edit and its invalidation intent together. Delivery can fail,
//! restart, or be paused while that intent remains pending. Keeping the row
//! and running a correctly configured relay against reachable destinations
//! remain necessary; atomic recording guarantees neither eventual nor prompt
//! delivery. Before delivery, a cache may still reuse the previous response
//! under its existing policy because it has not learned of the change.
//!
//! # Module map
//!
//! | Module | Role |
//! | --- | --- |
//! | [`groups`] | the application's cache groups, as types |
//! | [`mutation`] | the transaction that changes an article and records its intent |
//! | [`outbox`] | `radis_outbox`: enqueue (in a transaction), read, mark delivered |
//! | [`relay`] | the delivery task — the only HTTP client in the crate |
//! | [`web`] | routes, templates, and the `Delivery` declarations |
//! | [`db`] | pool, migrations, seed, read queries |
//! | [`config`] | flags and environment |
//!
//! The seam that matters runs between [`mutation`]/[`outbox`] and [`relay`]:
//! the first two are handed a database transaction and nothing else, and
//! `tests/structure.rs` fails the build if either ever acquires the ability
//! to make a network call.

#![forbid(unsafe_code)]

pub mod config;
pub mod db;
pub mod groups;
pub mod mutation;
pub mod outbox;
pub mod relay;
pub mod web;

use std::net::SocketAddr;
use std::sync::Arc;

use sqlx::PgPool;
use tokio::task::JoinHandle;

use crate::config::Config;
use crate::relay::RelayControl;
use crate::web::AppState;

/// The error type this crate's start-up path reports.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// A running application: the HTTP server, and optionally the relay.
///
/// Dropping this aborts both tasks. Aborting the relay mid-delivery is safe
/// in the only sense that matters — it can lose a `delivered_at` update, and
/// never a delivery intent.
#[derive(Debug)]
pub struct App {
    /// The address the server actually bound (useful when asked for port 0).
    pub addr: SocketAddr,
    /// The pool the application is using.
    pub pool: PgPool,
    /// The relay's run/pause switch. Present even when no relay runs in this
    /// process, in which case nothing observes it.
    pub relay: Arc<RelayControl>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for App {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// Connect, migrate, seed, serve, and (unless configured otherwise) start
/// the relay.
///
/// # Errors
///
/// Fails if relay settings are invalid, the database is unreachable, a
/// migration will not apply, or the listen address cannot be bound.
pub async fn start(config: Config) -> Result<App, BoxError> {
    if let Some(startup) = &config.relay {
        startup.config.validate()?;
    }
    let pool = db::connect(&config.database_url, config.schema.as_deref()).await?;
    if let Some(schema) = config.schema.as_deref() {
        db::create_schema(&pool, schema).await?;
    }
    db::migrate(&pool).await?;
    if config.seed {
        db::seed_if_empty(&pool).await?;
    }

    let relay_control = RelayControl::new(match &config.relay {
        Some(startup) => !startup.start_paused,
        None => false,
    });

    let state = AppState {
        pool: pool.clone(),
        relay: relay_control.clone(),
    };
    let router = web::router(state, config.admin_control);

    let relay_task = config
        .relay
        .map(|startup| relay::run(pool.clone(), startup.config, relay_control.clone()))
        .transpose()?;

    let listener = tokio::net::TcpListener::bind(&config.listen).await?;
    let addr = listener.local_addr()?;

    let mut tasks = Vec::new();
    tasks.push(tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, router).await {
            eprintln!("server stopped: {e}");
        }
    }));

    if let Some(task) = relay_task {
        tasks.push(tokio::spawn(task));
    }

    Ok(App {
        addr,
        pool,
        relay: relay_control,
        tasks,
    })
}
