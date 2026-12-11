//! EXAMPLE-02 (internal pre-launch audit): a locally-invalid outbox row must
//! not block delivery of every row behind it forever.
//!
//! Before this fix, `next_pending` always returned the *oldest* undelivered
//! row. A row the relay could never deliver — an empty `groups` array, or a
//! group name `radis_core::Group::new` rejects — would sit at the head of
//! that queue and be retried forever, and because it is always oldest-first,
//! every row committed after it would never be reached: a permanent,
//! self-inflicted invalidation outage from a single bad row.
//!
//! These tests drive the real `relay::run` loop against Postgres (no edge
//! process needed: a small in-process fake stands in for it, since what is
//! under test is outbox draining order, not cache behaviour) and prove:
//!
//! - a locally-invalid ("poison") row is quarantined, not retried forever;
//! - rows committed after it are still delivered;
//! - quarantined rows are visible via `outbox::quarantined`/`is_quarantined`;
//! - a row that is well-formed but simply cannot reach the edge is **never**
//!   quarantined — it keeps retrying, exactly as the durability law in
//!   `tests/durability.rs` requires.
//!
//! Needs Postgres; see `tests/support/mod.rs` for how to enable it.

mod support;

use std::time::{Duration, Instant};

use fullstack_postgres::outbox;
use fullstack_postgres::relay::{self, RelayConfig, RelayControl};
use support::TestDb;

/// A fake invalidation endpoint that always answers `204 No Content` —
/// standing in for a real, healthy `radis-edge` so these tests can exercise
/// `relay::run`'s outbox-draining behaviour without a child process.
async fn always_accepting_edge() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake edge");
    let addr = listener.local_addr().expect("read fake edge address");
    let app = axum::Router::new().route(
        "/.well-known/radis/invalidate",
        axum::routing::post(|| async { axum::http::StatusCode::NO_CONTENT }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/.well-known/radis/invalidate")
}

/// Insert a row the way a corrupted write or a bug outside this crate's own
/// `outbox::enqueue` might — bypassing `Group` validation entirely, the only
/// way a non-empty-but-malformed group name reaches the table (the
/// application's own `enqueue` cannot produce one; `mutation::edit_article`
/// only ever calls it with already-validated `Group`s).
async fn insert_poison_row(db: &TestDb) -> i64 {
    // `\u{7f}` (DEL) is outside the printable-ASCII range `Group::new`
    // requires, so this is a non-empty, one-dimensional, NULL-free `groups`
    // array (satisfying the migration's database-level shape check) but its
    // member still fails local validation at delivery time.
    let (id,): (i64,) =
        sqlx::query_as("INSERT INTO radis_outbox (groups) VALUES ($1) RETURNING id")
            .bind(vec!["\u{7f}not-printable".to_owned()])
            .fetch_one(&db.pool)
            .await
            .expect("insert the poison row");
    id
}

async fn insert_valid_row(db: &TestDb, group: &str) -> i64 {
    let (id,): (i64,) =
        sqlx::query_as("INSERT INTO radis_outbox (groups) VALUES ($1) RETURNING id")
            .bind(vec![group.to_owned()])
            .fetch_one(&db.pool)
            .await
            .expect("insert a valid row");
    id
}

async fn await_quarantined(db: &TestDb, id: i64, within: Duration) {
    let deadline = Instant::now() + within;
    loop {
        if outbox::is_quarantined(&db.pool, id)
            .await
            .expect("read quarantine state")
            == Some(true)
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "intent {id} was never quarantined"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// One case covered by the CHECK constraint added in migration 0002: a
/// `groups` array with zero elements is refused at the database boundary,
/// before the relay is ever involved.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_groups_array_is_rejected_by_the_database() {
    if support::database_url().is_none() {
        return;
    }
    let db = TestDb::fresh("quarantine_empty_check").await;

    let result: Result<(i64,), _> =
        sqlx::query_as("INSERT INTO radis_outbox (groups) VALUES ($1) RETURNING id")
            .bind(Vec::<String>::new())
            .fetch_one(&db.pool)
            .await;

    let err = result.expect_err("an empty groups array must violate the CHECK constraint");
    let message = err.to_string();
    assert!(
        message.contains("radis_outbox_groups_decodable") || message.contains("check constraint"),
        "expected a CHECK-constraint violation, got: {message}"
    );
}

/// **The headline test.** A poison row at the head of the queue is
/// quarantined, and every row committed after it is still delivered — no
/// head-of-line outage.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_poison_row_is_quarantined_and_does_not_block_later_rows() {
    if support::database_url().is_none() {
        return;
    }
    let db = TestDb::fresh("quarantine_poison_row").await;

    // Oldest first: the poison row is committed before either good row, so
    // the old oldest-first `next_pending` query would have retried it
    // forever and never reached the two rows below it.
    let poison_id = insert_poison_row(&db).await;
    let good_id_1 = insert_valid_row(&db, "article:1").await;
    let good_id_2 = insert_valid_row(&db, "article:2").await;

    let invalidate_url = always_accepting_edge().await;
    let control = RelayControl::new(true);
    let config = RelayConfig {
        invalidate_url,
        token: "test-token".to_owned(),
        // The fake edge above accepts unconditionally and does not check
        // this field; any well-formed origin is fine here.
        origin: "https://shop.example".to_owned(),
        poll_interval: Duration::from_millis(25),
        backoff_base: Duration::from_millis(25),
        backoff_max: Duration::from_millis(200),
        request_timeout: Duration::from_secs(5),
    };
    let relay_task =
        tokio::spawn(relay::run(db.pool.clone(), config, control.clone()).expect("valid relay"));

    // The poison row is resolved (quarantined), not retried forever …
    await_quarantined(&db, poison_id, Duration::from_secs(10)).await;
    // … and both rows behind it are still delivered — the whole point.
    db.await_delivered(good_id_1, Duration::from_secs(10)).await;
    db.await_delivered(good_id_2, Duration::from_secs(10)).await;

    // Dead-letter visibility: the quarantined row is findable, with the
    // diagnosis that made it unquarantineable-by-retrying.
    assert_eq!(
        outbox::is_delivered(&db.pool, poison_id).await.unwrap(),
        Some(false)
    );
    let quarantined = outbox::quarantined(&db.pool)
        .await
        .expect("list quarantined rows");
    assert_eq!(quarantined.len(), 1, "{quarantined:?}");
    assert_eq!(quarantined[0].id, poison_id);
    let last_error = quarantined[0]
        .last_error
        .as_deref()
        .expect("a quarantined row records why");
    assert!(
        last_error.contains("not well-formed"),
        "expected a diagnosis naming the malformed group: {last_error}"
    );

    // A quarantined row is not "pending": next_pending and pending_count both
    // agree it is gone from the relay's view, permanently.
    assert_eq!(outbox::pending_count(&db.pool).await.unwrap(), 0);
    assert!(outbox::next_pending(&db.pool).await.unwrap().is_none());

    relay_task.abort();
}

/// The complement to the headline test: a row that is well-formed but simply
/// cannot reach the edge is **never** quarantined. Quarantine is for local
/// invalidity only — an unreachable edge keeps retrying forever, which is
/// what `tests/durability.rs`'s
/// `an_unreachable_edge_leaves_the_intent_pending_with_a_diagnosis` already
/// proves for delivery; this asserts the quarantine flag specifically stays
/// unset while that happens.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreachable_edge_never_quarantines_a_well_formed_row() {
    if support::database_url().is_none() {
        return;
    }
    let db = TestDb::fresh("quarantine_unreachable_edge").await;
    let id = insert_valid_row(&db, "article:1").await;

    let dead_port = support::free_port();
    let control = RelayControl::new(true);
    let config = RelayConfig {
        invalidate_url: format!("http://127.0.0.1:{dead_port}/.well-known/radis/invalidate"),
        token: "test-token".to_owned(),
        // Nothing is listening on `dead_port`; any well-formed origin is
        // fine here.
        origin: "https://shop.example".to_owned(),
        poll_interval: Duration::from_millis(25),
        backoff_base: Duration::from_millis(25),
        backoff_max: Duration::from_millis(100),
        request_timeout: Duration::from_secs(2),
    };
    let relay_task =
        tokio::spawn(relay::run(db.pool.clone(), config, control.clone()).expect("valid relay"));

    // Give it a few failed attempts, then assert it is still pending, still
    // un-quarantined, and — because `record_failure` (not `quarantine`) is
    // what runs on this path — the retry loop is still live.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let attempts_row: (i32,) =
            sqlx::query_as("SELECT attempts FROM radis_outbox WHERE id = $1")
                .bind(id)
                .fetch_one(&db.pool)
                .await
                .expect("read attempts");
        if attempts_row.0 >= 3 {
            break;
        }
        assert!(Instant::now() < deadline, "the relay never retried");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert_eq!(
        outbox::is_quarantined(&db.pool, id).await.unwrap(),
        Some(false)
    );
    assert_eq!(
        outbox::is_delivered(&db.pool, id).await.unwrap(),
        Some(false)
    );
    assert_eq!(outbox::pending_count(&db.pool).await.unwrap(), 1);
    assert!(outbox::quarantined(&db.pool).await.unwrap().is_empty());

    relay_task.abort();
}

/// A malformed static origin is an operator configuration error, not
/// evidence that every valid pending row is poison. Correcting it must be
/// enough to resume delivery without manually restoring dead letters.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_relay_origin_preserves_pending_rows_for_a_corrected_restart() {
    if support::database_url().is_none() {
        return;
    }
    let db = TestDb::fresh("quarantine_bad_config").await;
    let id = insert_valid_row(&db, "article:1").await;
    let mut config = RelayConfig {
        invalidate_url: always_accepting_edge().await,
        token: "test-token".to_owned(),
        origin: "https://shop.example/not-an-origin".to_owned(),
        poll_interval: Duration::from_millis(25),
        ..RelayConfig::default()
    };

    assert!(relay::run(db.pool.clone(), config.clone(), RelayControl::new(true)).is_err());
    let state: (bool, bool, i32, Option<String>) = sqlx::query_as(
        "SELECT delivered_at IS NOT NULL, quarantined_at IS NOT NULL, attempts, last_error \
         FROM radis_outbox WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(state, (false, false, 0, None), "row must remain untouched");
    assert_eq!(outbox::pending_count(&db.pool).await.unwrap(), 1);

    config.origin = "https://shop.example".to_owned();
    let relay_task = tokio::spawn(
        relay::run(db.pool.clone(), config, RelayControl::new(true)).expect("valid relay"),
    );
    db.await_delivered(id, Duration::from_secs(10)).await;
    assert_eq!(
        outbox::is_quarantined(&db.pool, id).await.unwrap(),
        Some(false)
    );
    assert_eq!(outbox::pending_count(&db.pool).await.unwrap(), 0);
    relay_task.abort();
    let _ = relay_task.await;
}

/// Regression (the EXAMPLE-02 class): migration 0002 says its CHECK
/// rejects "every array shape the relay cannot decode", but sqlx decodes a
/// `Vec<String>` only from a one-based array. A non-empty, one-dimensional,
/// NULL-free array with lower bound 0 (a literal like this one, or an
/// operator's `UPDATE radis_outbox SET groups[0] = ...`) passes that CHECK.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_zero_based_groups_array_does_not_block_later_rows() {
    if support::database_url().is_none() {
        return;
    }
    let db = TestDb::fresh("zero_based_array").await;
    let inserted: Result<(i64,), _> = sqlx::query_as(
        "INSERT INTO radis_outbox (groups) VALUES ('[0:0]={article:0}'::text[]) RETURNING id",
    )
    .fetch_one(&db.pool)
    .await;
    eprintln!("zero-based insert: {inserted:?}");
    let good_id = insert_valid_row(&db, "article:1").await;
    if inserted.is_ok() {
        eprintln!(
            "next_pending with that row at the head: {:?}",
            outbox::next_pending(&db.pool)
                .await
                .map_err(|e| e.to_string())
        );
    }

    let config = RelayConfig {
        invalidate_url: always_accepting_edge().await,
        token: "test-token".to_owned(),
        origin: "https://shop.example".to_owned(),
        poll_interval: Duration::from_millis(25),
        backoff_base: Duration::from_millis(25),
        backoff_max: Duration::from_millis(200),
        request_timeout: Duration::from_secs(5),
    };
    let relay_task = tokio::spawn(
        relay::run(db.pool.clone(), config, RelayControl::new(true)).expect("valid relay"),
    );
    // The property: a valid intent committed after the bad row is delivered.
    db.await_delivered(good_id, Duration::from_secs(10)).await;
    relay_task.abort();
}
