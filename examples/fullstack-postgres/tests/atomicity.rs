//! The invariant itself, at the transaction boundary.
//!
//! These two tests are the whole claim in its smallest form: after a
//! successful mutation both the article *and* its invalidation intent are
//! observable; after a failed one, neither is. No edge, no relay, no HTTP —
//! just Postgres deciding, once, for both writes.
//!
//! Needs Postgres; see `tests/support/mod.rs` for how to enable it.

mod support;

use std::time::Duration;

use fullstack_postgres::mutation::{self, ArticleEdit};
use support::TestDb;

fn edit() -> ArticleEdit {
    ArticleEdit {
        title: "after".to_owned(),
        body: "the edited body".to_owned(),
    }
}

/// **Test 1 — commit atomicity.** A committed mutation leaves both the new
/// article state and a pending invalidation intent for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_commit_makes_the_article_and_the_intent_durable_together() {
    if support::database_url().is_none() {
        return;
    }
    let db = TestDb::fresh("commit_atomicity").await;
    let id = db.insert_article("before", "the original body").await;

    let mut tx = db.pool.begin().await.expect("begin");
    let staged = mutation::edit_article(&mut tx, id, &edit())
        .await
        .expect("the mutation runs")
        .expect("the article exists");
    tx.commit().await.expect("commit");

    // Application state changed …
    assert_eq!(
        db.article(id).await,
        ("after".to_owned(), "the edited body".to_owned())
    );

    // … and the delivery intent is there, undelivered, naming exactly the
    // groups the application declared — not groups derived from the schema.
    let outbox = db.outbox().await;
    assert_eq!(outbox.len(), 1, "exactly one intent: {outbox:?}");
    let (row_id, groups, delivered) = outbox.into_iter().next().unwrap();
    assert_eq!(row_id, staged.intent_id);
    assert_eq!(
        groups,
        vec![format!("article:{id}"), "articles:index".into()]
    );
    assert!(
        !delivered,
        "nothing has been delivered yet, by construction"
    );
}

/// **Test 2 — rollback atomicity.** A mutation that does not commit leaves
/// neither the article change nor an intent to invalidate it.
///
/// This is the half that makes the invariant worth stating. An outbox that
/// only guaranteed "the intent is written" would be a mechanism for
/// invalidating caches on edits that never happened.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rollback_loses_the_article_and_the_intent_together() {
    if support::database_url().is_none() {
        return;
    }
    let db = TestDb::fresh("rollback_atomicity").await;
    let id = db.insert_article("before", "the original body").await;

    let mut tx = db.pool.begin().await.expect("begin");
    let staged = mutation::edit_article(&mut tx, id, &edit())
        .await
        .expect("the mutation runs")
        .expect("the article exists");

    // Both writes are staged and visible *inside* this transaction …
    let (staged_title,): (String,) = sqlx::query_as("SELECT title FROM articles WHERE id = $1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .expect("read inside the transaction");
    assert_eq!(staged_title, "after");
    let (staged_intents,): (i64,) = sqlx::query_as("SELECT count(*) FROM radis_outbox")
        .fetch_one(&mut *tx)
        .await
        .expect("count inside the transaction");
    assert_eq!(staged_intents, 1);

    // … and then something goes wrong.
    tx.rollback().await.expect("rollback");

    assert_eq!(
        db.article(id).await,
        ("before".to_owned(), "the original body".to_owned()),
        "the article must be untouched"
    );
    assert_eq!(
        db.outbox().await,
        Vec::new(),
        "intent {} must not exist: an invalidation for an edit that never \
         happened would evict correct cached content for nothing",
        staged.intent_id
    );
}

/// A mutation that matches no article stages nothing at all — no state
/// change, so no intent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_such_article_stages_no_intent() {
    if support::database_url().is_none() {
        return;
    }
    let db = TestDb::fresh("missing_article").await;

    let mut tx = db.pool.begin().await.expect("begin");
    let staged = mutation::edit_article(&mut tx, 987_654, &edit())
        .await
        .expect("the mutation runs");
    assert!(staged.is_none());
    tx.commit().await.expect("commit");

    assert_eq!(db.outbox().await, Vec::new());
}

/// Two edits in one transaction commit two intents, and neither is
/// coalesced away. Delivery is at-least-once; it is not at-most-once, and
/// nothing here quietly de-duplicates on the producer side either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_committed_edit_records_its_own_intent() {
    if support::database_url().is_none() {
        return;
    }
    let db = TestDb::fresh("two_edits_two_intents").await;
    let first = db.insert_article("a", "a").await;
    let second = db.insert_article("b", "b").await;

    let mut tx = db.pool.begin().await.expect("begin");
    mutation::edit_article(&mut tx, first, &edit())
        .await
        .expect("first edit")
        .expect("exists");
    mutation::edit_article(&mut tx, second, &edit())
        .await
        .expect("second edit")
        .expect("exists");
    tx.commit().await.expect("commit");

    let outbox = db.outbox().await;
    assert_eq!(outbox.len(), 2);
    assert_eq!(
        outbox[0].1,
        vec![format!("article:{first}"), "articles:index".into()]
    );
    assert_eq!(
        outbox[1].1,
        vec![format!("article:{second}"), "articles:index".into()]
    );

    // And nothing delivered them: no relay is running in this test.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(outbox.iter().all(|(_, _, delivered)| !delivered));
}
