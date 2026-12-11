//! The heart of this example: the one function that changes an article.
//!
//! ```text
//!   BEGIN
//!     UPDATE articles     SET title, body, updated_at   ← application state
//!     INSERT radis_outbox (groups)                      ← delivery intent
//!   COMMIT
//!   ─────────────────────────────────────────────────────────────────
//!   (returns — the caller has both, or neither)
//!
//!   … later, in another process-lifetime if need be:
//!   relay: SELECT … → POST /.well-known/radis/invalidate → UPDATE delivered_at
//! ```
//!
//! # Keeping network calls outside the transaction
//!
//! [`edit_article`] takes a [`PgTransaction`] and an [`ArticleEdit`]. That is
//! the inputs this implementation uses. It is handed no HTTP client, no edge URL, no
//! bearer token, and no handle to the relay; there is nothing in scope it
//! currently calls to reach the edge.
//! The `reqwest::Client` this crate owns is constructed in [`crate::relay`]
//! and never leaves it.
//!
//! `tests/structure.rs` checks this module and `outbox` for known HTTP
//! dependencies as a review safeguard. This is not a Rust capability
//! boundary: a future edit could construct a client locally without changing
//! this function's signature. Review must still prevent a network call while
//! the database transaction is open; delivery belongs in the relay.
//!
//! # Why the groups are named here, and not derived
//!
//! The invalidation set is written out explicitly, in application terms:
//! editing article `id` invalidates `ArticleId(id)` *and* [`ArticleIndex`],
//! because the index page renders this article's title. Nothing infers that
//! from the schema, and nothing should — see the README's "The database
//! dependency graph is not the cache dependency graph".

use radis_core::{Group, IntoGroup};

use crate::groups::{ArticleId, ArticleIndex};
use crate::outbox::{self, PgTransaction};

/// The new content for an article.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArticleEdit {
    /// New title.
    pub title: String,
    /// New body.
    pub body: String,
}

/// What [`edit_article`] staged, once the caller commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedEdit {
    /// The `radis_outbox` row this edit wrote.
    pub intent_id: i64,
    /// The groups that row will invalidate, for logging and for the caller's
    /// own assertions. These are already recorded in the row itself; the
    /// relay reads them from there, never from here.
    pub groups: Vec<Group>,
}

/// Update an article and record the invalidation its change implies — both
/// in the caller's transaction, neither on its own.
///
/// Returns `Ok(None)` if there is no such article, in which case nothing was
/// staged at all: no state change, and therefore no invalidation intent.
///
/// The name is `staged`, not `committed`, deliberately: this function cannot
/// commit, because the transaction belongs to the caller. Whether these two
/// writes become durable is one `COMMIT`, decided in one place, for both of
/// them.
pub async fn edit_article(
    tx: &mut PgTransaction<'_>,
    id: i64,
    edit: &ArticleEdit,
) -> sqlx::Result<Option<StagedEdit>> {
    let updated =
        sqlx::query("UPDATE articles SET title = $2, body = $3, updated_at = now() WHERE id = $1")
            .bind(id)
            .bind(&edit.title)
            .bind(&edit.body)
            .execute(&mut **tx)
            .await?;

    if updated.rows_affected() == 0 {
        return Ok(None);
    }

    // The application declares what this change invalidates. Editing an
    // article changes the article page and the index page that lists its
    // title, so both groups go stale — and both are named here, at the
    // mutation, by the code that knows why.
    let groups = vec![ArticleId(id).into_group(), ArticleIndex.into_group()];

    let intent_id = outbox::enqueue(tx, &groups).await?;

    Ok(Some(StagedEdit { intent_id, groups }))
}
