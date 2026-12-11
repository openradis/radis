//! Pool setup, migrations, seed data, and the read queries the pages use.
//!
//! Every query in this crate is a runtime-checked [`sqlx::query()`] /
//! [`sqlx::query_as()`] with bound parameters — never `sqlx::query!`. That is
//! what lets the workspace build with no `DATABASE_URL` and no checked-in
//! `.sqlx` metadata directory, on a machine with no Postgres at all, and
//! `tests/structure.rs` asserts it rather than trusting it.
//!
//! The one place SQL is assembled rather than written out is the optional
//! `SET search_path`, which sqlx 0.9 makes you acknowledge with
//! [`AssertSqlSafe`]. The schema name is validated against
//! `[a-z0-9_]+` first — see [`connect`].

use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, Executor, PgPool};

/// The embedded migration set (`migrations/`), compiled into the binary.
pub static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// An article, as the article page renders it.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Article {
    /// Primary key.
    pub id: i64,
    /// Headline.
    pub title: String,
    /// Body text.
    pub body: String,
    /// Last write, rendered to a string **in Postgres**, so this example
    /// needs no Rust date/time dependency at all.
    pub updated_at: String,
}

/// One row of the index page.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ArticleSummary {
    /// Primary key.
    pub id: i64,
    /// Headline.
    pub title: String,
}

/// Open a pool, optionally pinning every connection to one Postgres schema.
///
/// The schema hook is what lets the test suite give each test its own
/// namespace in one database (see `tests/support`), and is unused by the
/// running application, which lives in `public`.
///
/// # Errors
///
/// Fails if `database_url` will not parse, if `schema` is not a plain
/// identifier, or if the first connection cannot be established.
pub async fn connect(database_url: &str, schema: Option<&str>) -> Result<PgPool, sqlx::Error> {
    let options: PgConnectOptions = database_url.parse()?;
    let mut pool = PgPoolOptions::new()
        .max_connections(8)
        .acquire_timeout(Duration::from_secs(10));

    if let Some(schema) = schema {
        // Interpolated into SQL, so it is checked rather than trusted, even
        // though every caller today passes a literal.
        if schema.is_empty()
            || !schema
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            return Err(sqlx::Error::Configuration(
                format!("not a usable schema name: {schema:?}").into(),
            ));
        }
        let statement = format!("SET search_path TO {schema}");
        pool = pool.after_connect(move |conn, _meta| {
            let statement = statement.clone();
            Box::pin(async move {
                conn.execute(sqlx::query(AssertSqlSafe(statement))).await?;
                Ok(())
            })
        });
    }

    pool.connect_with(options).await
}

/// Create `schema` if it is not already there.
///
/// Called before [`migrate`] when a schema was requested.
///
/// # Errors
///
/// Fails if the statement cannot be executed.
pub async fn create_schema(pool: &PgPool, schema: &str) -> Result<(), sqlx::Error> {
    pool.execute(sqlx::query(AssertSqlSafe(format!(
        "CREATE SCHEMA IF NOT EXISTS {schema}"
    ))))
    .await?;
    Ok(())
}

/// Bring the database up to date with `migrations/`.
///
/// # Errors
///
/// Fails if a migration cannot be applied, or if an already-applied
/// migration's checksum no longer matches.
pub async fn migrate(pool: &PgPool) -> Result<(), sqlx::migrate::MigrateError> {
    MIGRATIONS.run(pool).await
}

/// Insert a couple of articles, but only into an empty `articles` table.
///
/// Idempotent, so the application can call it on every start.
///
/// # Errors
///
/// Fails if the insert cannot be executed.
pub async fn seed_if_empty(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let (count,): (i64,) = sqlx::query_as("SELECT count(*) FROM articles")
        .fetch_one(&mut *tx)
        .await?;
    if count > 0 {
        tx.rollback().await?;
        return Ok(0);
    }

    let seed = [
        (
            "Own your delivery",
            "RADIS lets an application declare its own cache semantics in portable HTTP.",
        ),
        (
            "Committed state, committed intent",
            "If the article commits, the invalidation intent commits with it.",
        ),
    ];
    for (title, body) in seed {
        sqlx::query("INSERT INTO articles (title, body) VALUES ($1, $2)")
            .bind(title)
            .bind(body)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(seed.len() as u64)
}

/// Every article, for the index page.
///
/// # Errors
///
/// Fails if the query cannot be executed.
pub async fn list_articles(pool: &PgPool) -> Result<Vec<ArticleSummary>, sqlx::Error> {
    sqlx::query_as("SELECT id, title FROM articles ORDER BY id")
        .fetch_all(pool)
        .await
}

/// One article, for the article and edit pages.
///
/// # Errors
///
/// Fails if the query cannot be executed.
pub async fn get_article(pool: &PgPool, id: i64) -> Result<Option<Article>, sqlx::Error> {
    // `updated_at` is rendered to a string in Postgres, so this example
    // needs no Rust date/time crate at all.
    sqlx::query_as(
        "SELECT id, title, body, \
         to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SSZ') AS updated_at \
         FROM articles WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}
