//! The transactional outbox: `radis_outbox`.
//!
//! This module is one half of the seam this whole example exists to
//! demonstrate. [`enqueue`] is the *write* side and takes a
//! [`Transaction`] — so an invalidation intent can only ever be recorded
//! inside the same transaction as the application state change it describes.
//! Everything else here is the *read* side the relay uses, and it operates on
//! a pool, outside any application transaction.
//!
//! # What this module cannot do
//!
//! It holds no HTTP client, receives no edge URL, and has no dependency that
//! could open a socket. That is not a convention — it is the module's whole
//! dependency surface (`sqlx` and `radis_core`), and
//! `tests/structure.rs` asserts it stays that way. Delivery lives in
//! [`crate::relay`].
//!
//! # What a row means
//!
//! A row in `radis_outbox` is a fact about a commit that already happened:
//! *these group names must be invalidated because this transaction
//! committed*. It carries the group names themselves rather than a
//! foreign key to `articles`, so the relay never re-reads mutable
//! application state to work out what to deliver. By the time the relay runs,
//! the article may have been edited twice more; the intent recorded here is
//! still exactly right, because it describes the commit, not the current
//! state.

use radis_core::Group;
use sqlx::{PgPool, Postgres, Transaction};

/// A `radis_outbox` transaction, as this crate spells it.
pub type PgTransaction<'a> = Transaction<'a, Postgres>;

/// One undelivered invalidation intent, as the relay sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingIntent {
    /// Primary key, used to mark the row delivered afterwards.
    pub id: i64,
    /// The group names to invalidate, exactly as recorded at commit time.
    pub groups: Vec<String>,
    /// How many delivery attempts have already failed for this row.
    pub attempts: i32,
}

/// One quarantined invalidation intent — locally invalid, and reported
/// rather than retried forever. See [`quarantine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantinedIntent {
    /// Primary key.
    pub id: i64,
    /// The group names as recorded — whatever made them locally invalid.
    pub groups: Vec<String>,
    /// How many attempts were made before quarantine (usually 1: local
    /// validation fails on the first try, every time, with no network
    /// involved).
    pub attempts: i32,
    /// Why this row can never be delivered, from
    /// `relay::DeliveryError::to_string()`.
    pub last_error: Option<String>,
}

/// Record an invalidation intent **inside** the caller's transaction.
///
/// This is the only way a row enters `radis_outbox`, and it is deliberately
/// impossible to call without a transaction in hand. If the caller's
/// transaction rolls back, this row was never written; if it commits, this
/// row committed with it. There is no third outcome, and no window in which
/// one exists without the other — that is the durability invariant, and it is
/// enforced by Postgres, not by this code.
///
/// Returns the new row's id.
pub async fn enqueue(tx: &mut PgTransaction<'_>, groups: &[Group]) -> sqlx::Result<i64> {
    // `Group` is validated already; store the plain strings, because that is
    // what goes on the wire (RFC 9875 groups are opaque strings) and what the
    // relay will hand back to `radis_http`.
    let names: Vec<String> = groups.iter().map(|g| g.as_str().to_owned()).collect();

    let (id,): (i64,) =
        sqlx::query_as("INSERT INTO radis_outbox (groups) VALUES ($1) RETURNING id")
            .bind(&names)
            .fetch_one(&mut **tx)
            .await?;
    Ok(id)
}

/// The oldest intent the edge has not accepted yet, if any.
///
/// Excludes quarantined rows (see [`quarantine`]): a row that can never be
/// delivered must not keep the relay from ever looking past it to the rows
/// behind it. This is the query that makes that true — a quarantined row
/// simply stops being "pending" at all.
///
/// Deliberately a plain `SELECT`, not `FOR UPDATE SKIP LOCKED`: this example
/// runs exactly one relay. See the README's "One relay, on purpose".
pub async fn next_pending(pool: &PgPool) -> sqlx::Result<Option<PendingIntent>> {
    let row: Option<(i64, Vec<String>, i32)> = sqlx::query_as(
        "SELECT id, groups, attempts \
         FROM radis_outbox \
         WHERE delivered_at IS NULL AND quarantined_at IS NULL \
         ORDER BY created_at, id \
         LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;

    Ok(row.map(|(id, groups, attempts)| PendingIntent {
        id,
        groups,
        attempts,
    }))
}

/// Mark an intent delivered, in its own transaction.
///
/// This commits *after* the edge has already accepted the invalidation. The
/// gap between those two events is the at-least-once window, and it is
/// deliberate: a crash inside it leaves the intent pending for replay on
/// restart. Repetition is logically idempotent but costs requests and can
/// invalidate intervening refills; it is not a distributed transaction.
pub async fn mark_delivered(pool: &PgPool, id: i64) -> sqlx::Result<()> {
    sqlx::query("UPDATE radis_outbox SET delivered_at = now(), last_error = NULL WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Record a failed attempt: bump the counter, keep the diagnosis.
///
/// The row stays undelivered, so the next pass picks it up again.
pub async fn record_failure(pool: &PgPool, id: i64, error: &str) -> sqlx::Result<()> {
    // Keep the column bounded; a long transport error is no more diagnostic
    // than its first 500 characters.
    let error: String = error.chars().take(500).collect();
    sqlx::query("UPDATE radis_outbox SET attempts = attempts + 1, last_error = $2 WHERE id = $1")
        .bind(id)
        .bind(error)
        .execute(pool)
        .await?;
    Ok(())
}

/// Quarantine a row: it is locally invalid (see
/// `relay::DeliveryError::is_locally_invalid`) and will never be
/// deliverable no matter how many times it is retried, so stop retrying it
/// and make that fact loudly visible instead.
///
/// This is a **different outcome from [`record_failure`]**, not a variant of
/// it: `record_failure` means "try again later, this might still work";
/// `quarantine` means "this can never work, and continuing to retry it
/// would only block every row behind it forever." Quarantine is for local
/// invalidity only — a row that is well-formed but simply cannot reach the
/// edge is never quarantined; see the README's "Dead-letter visibility".
pub async fn quarantine(pool: &PgPool, id: i64, error: &str) -> sqlx::Result<()> {
    let error: String = error.chars().take(500).collect();
    sqlx::query(
        "UPDATE radis_outbox \
         SET attempts = attempts + 1, last_error = $2, quarantined_at = now() \
         WHERE id = $1",
    )
    .bind(id)
    .bind(error)
    .execute(pool)
    .await?;
    Ok(())
}

/// Whether a given intent has been delivered — `None` if there is no such
/// row. Used by tests and by the walkthrough's evidence step.
pub async fn is_delivered(pool: &PgPool, id: i64) -> sqlx::Result<Option<bool>> {
    let row: Option<(bool,)> =
        sqlx::query_as("SELECT delivered_at IS NOT NULL FROM radis_outbox WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|(delivered,)| delivered))
}

/// Whether a given intent has been quarantined — `None` if there is no such
/// row. Used by tests and available to operators the same way
/// [`is_delivered`] is.
pub async fn is_quarantined(pool: &PgPool, id: i64) -> sqlx::Result<Option<bool>> {
    let row: Option<(bool,)> =
        sqlx::query_as("SELECT quarantined_at IS NOT NULL FROM radis_outbox WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|(quarantined,)| quarantined))
}

/// How many intents are still waiting for the edge to accept them.
///
/// Quarantined rows are not "waiting" — they will never be delivered — so
/// this excludes them, matching [`next_pending`].
pub async fn pending_count(pool: &PgPool) -> sqlx::Result<i64> {
    let (count,): (i64,) = sqlx::query_as(
        "SELECT count(*) FROM radis_outbox \
         WHERE delivered_at IS NULL AND quarantined_at IS NULL",
    )
    .fetch_one(pool)
    .await?;
    Ok(count)
}

/// Every relay-quarantined row, oldest first — the dead-letter list.
///
/// Migration 0002 can also quarantine legacy Postgres arrays that cannot be
/// represented as `Vec<String>` (NULL elements or multiple dimensions).
/// Inspect those exceptional dead letters with the raw SQL in the README's
/// "Dead-letter visibility" section instead.
pub async fn quarantined(pool: &PgPool) -> sqlx::Result<Vec<QuarantinedIntent>> {
    let rows: Vec<(i64, Vec<String>, i32, Option<String>)> = sqlx::query_as(
        "SELECT id, groups, attempts, last_error \
         FROM radis_outbox \
         WHERE quarantined_at IS NOT NULL \
         ORDER BY quarantined_at, id",
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|(id, groups, attempts, last_error)| QuarantinedIntent {
            id,
            groups,
            attempts,
            last_error,
        })
        .collect())
}
