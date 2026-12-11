//! A real 0001 -> 0002 upgrade, including the malformed array shapes that
//! the original schema allowed but `sqlx` cannot decode as `Vec<String>`.
//!
//! This is deliberately not a fresh-schema migration test. It applies only
//! 0001, writes the three legacy poison shapes, then asks the normal embedded
//! migrator to finish the upgrade. The assertions prove both sides of the
//! boundary: old poison rows become dead letters, while every new malformed
//! row is rejected before it can enter the relay's pending queue.
//!
//! Needs Postgres; see `tests/support/mod.rs` for how to enable it.

mod support;

use fullstack_postgres::{db, outbox};
use sqlx::migrate::Migrator;
use support::TestDb;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_malformed_arrays_are_quarantined_before_the_stronger_check_is_added() {
    if support::database_url().is_none() {
        return;
    }
    let test_db = TestDb::unmigrated("migration_upgrade_malformed_arrays").await;

    // Build an actual version-1 database through SQLx's migration machinery,
    // rather than approximating the old schema in test code.
    let migration_one = db::MIGRATIONS
        .iter()
        .find(|migration| migration.version == 1)
        .expect("migration 0001 is embedded")
        .clone();
    Migrator::with_migrations(vec![migration_one])
        .run(&test_db.pool)
        .await
        .expect("migration 0001 applies by itself");

    // All three were legal under 0001. Each is poisonous to the relay's
    // `Vec<String>` row decoder for a different reason.
    let (empty_id,): (i64,) =
        sqlx::query_as("INSERT INTO radis_outbox (groups) VALUES (ARRAY[]::text[]) RETURNING id")
            .fetch_one(&test_db.pool)
            .await
            .expect("0001 permits an empty array");
    let (null_id,): (i64,) = sqlx::query_as(
        "INSERT INTO radis_outbox (groups) VALUES (ARRAY['legacy', NULL]::text[]) RETURNING id",
    )
    .fetch_one(&test_db.pool)
    .await
    .expect("0001 permits a NULL array element");
    let (multidimensional_id,): (i64,) = sqlx::query_as(
        "INSERT INTO radis_outbox (groups) \
         VALUES (ARRAY[['legacy-a', 'legacy-b'], ['legacy-c', 'legacy-d']]::text[]) \
         RETURNING id",
    )
    .fetch_one(&test_db.pool)
    .await
    .expect("0001 permits a multidimensional array");

    // The normal migrator sees 0001 in `_sqlx_migrations`, validates its
    // checksum, and applies only the now-pending 0002.
    db::MIGRATIONS
        .run(&test_db.pool)
        .await
        .expect("a populated 0001 database upgrades through 0002");

    let poison_ids = vec![empty_id, null_id, multidimensional_id];
    let quarantined: Vec<(i64, bool, i32, Option<String>)> = sqlx::query_as(
        "SELECT id, quarantined_at IS NOT NULL, attempts, last_error \
         FROM radis_outbox WHERE id = ANY($1) ORDER BY id",
    )
    .bind(&poison_ids)
    .fetch_all(&test_db.pool)
    .await
    .expect("read migrated legacy rows without decoding their groups");
    assert_eq!(quarantined.len(), 3, "all three legacy rows remain visible");
    for (id, is_quarantined, attempts, last_error) in quarantined {
        assert!(is_quarantined, "legacy poison row {id} was left pending");
        assert_eq!(attempts, 0, "migration is not a delivery attempt");
        assert_eq!(
            last_error.as_deref(),
            Some(
                "quarantined by migration 0002: groups must be a non-empty, \
                 one-dimensional array with no NULL elements"
            ),
            "legacy poison row {id} needs an operator-visible diagnosis"
        );
    }

    // `NOT VALID` skips only the scan of those preserved legacy dead letters.
    // PostgreSQL still enforces the CHECK for every row written after 0002.
    let malformed_insertions = [
        (
            "empty",
            sqlx::query("INSERT INTO radis_outbox (groups) VALUES (ARRAY[]::text[])")
                .execute(&test_db.pool)
                .await,
        ),
        (
            "NULL element",
            sqlx::query("INSERT INTO radis_outbox (groups) VALUES (ARRAY['new', NULL]::text[])")
                .execute(&test_db.pool)
                .await,
        ),
        (
            "multidimensional",
            sqlx::query(
                "INSERT INTO radis_outbox (groups) \
                 VALUES (ARRAY[['new-a', 'new-b'], ['new-c', 'new-d']]::text[])",
            )
            .execute(&test_db.pool)
            .await,
        ),
    ];
    for (shape, result) in malformed_insertions {
        let error = result.expect_err("0002 must reject every malformed array shape");
        assert!(
            error.to_string().contains("radis_outbox_groups_decodable"),
            "expected the strengthened CHECK to reject the {shape} array, got: {error}"
        );
    }

    // The old malformed rows are filtered in SQL before decoding, so a valid
    // intent written after the upgrade is immediately processable instead of
    // being hidden behind a permanent decoder error at the queue head.
    let valid_groups = vec!["article:after-upgrade".to_owned()];
    let (valid_id,): (i64,) =
        sqlx::query_as("INSERT INTO radis_outbox (groups) VALUES ($1) RETURNING id")
            .bind(&valid_groups)
            .fetch_one(&test_db.pool)
            .await
            .expect("a valid one-dimensional array remains accepted");
    let pending = outbox::next_pending(&test_db.pool)
        .await
        .expect("the pending query can decode its first result")
        .expect("the valid row is pending");
    assert_eq!(pending.id, valid_id);
    assert_eq!(pending.groups, valid_groups);
    assert_eq!(outbox::pending_count(&test_db.pool).await.unwrap(), 1);
}

/// Regression: the same zero-based shape written under 0001 must
/// not survive the upgrade as a pending head-of-line row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_zero_based_array_is_not_left_pending_by_the_upgrade() {
    if support::database_url().is_none() {
        return;
    }
    let test_db = TestDb::unmigrated("upgrade_zero_based").await;
    let migration_one = db::MIGRATIONS
        .iter()
        .find(|migration| migration.version == 1)
        .expect("migration 0001 is embedded")
        .clone();
    Migrator::with_migrations(vec![migration_one])
        .run(&test_db.pool)
        .await
        .expect("migration 0001 applies by itself");
    let (zero_id,): (i64,) = sqlx::query_as(
        "INSERT INTO radis_outbox (groups) VALUES ('[0:0]={legacy}'::text[]) RETURNING id",
    )
    .fetch_one(&test_db.pool)
    .await
    .expect("0001 permits a zero-based array");
    db::MIGRATIONS
        .run(&test_db.pool)
        .await
        .expect("a populated 0001 database upgrades");

    // Positive control: a valid intent written after the upgrade.
    let valid_groups = vec!["article:after-upgrade".to_owned()];
    let (valid_id,): (i64,) =
        sqlx::query_as("INSERT INTO radis_outbox (groups) VALUES ($1) RETURNING id")
            .bind(&valid_groups)
            .fetch_one(&test_db.pool)
            .await
            .expect("a valid row is accepted");
    let pending = outbox::next_pending(&test_db.pool).await;
    assert!(
        pending.is_ok(),
        "legacy zero-based row {zero_id} poisons next_pending and hides row {valid_id}: {:?}",
        pending.err().map(|e| e.to_string())
    );
    assert_eq!(pending.unwrap().expect("valid row pending").id, valid_id);
}
