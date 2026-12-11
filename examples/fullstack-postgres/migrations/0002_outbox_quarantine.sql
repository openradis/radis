-- Quarantine support for locally-invalid outbox rows (internal pre-launch
-- audit finding EXAMPLE-02: "poison outbox row").
--
-- Without this, `next_pending` always returns the *oldest* undelivered row,
-- oldest first. A row that can never be delivered no matter how many times
-- it is retried -- because it is malformed, not because the edge is
-- unreachable -- would sit at the head of that queue forever and block
-- every row behind it: a permanent, self-inflicted invalidation outage.
--
-- Quarantine is strictly for rows that are *locally* invalid: an empty
-- `groups` array, or a group name `radis_core::Group::new` rejects. A row
-- that is well formed but simply fails to reach the edge is never
-- quarantined -- it keeps retrying forever, exactly as the durability law
-- requires (see `relay.rs`'s `DeliveryError::is_locally_invalid`).
ALTER TABLE radis_outbox ADD COLUMN quarantined_at timestamptz;

-- Databases created by 0001 had no array-shape constraint. Quarantine any
-- legacy row that sqlx cannot decode as `Vec<String>` *before* rebuilding
-- the pending index: an empty array has no dimensions, a NULL element cannot
-- decode as `String`, and sqlx intentionally rejects multidimensional arrays.
-- `CASE` is important here because Postgres' `array_position` itself errors
-- on a multidimensional array.
UPDATE radis_outbox
SET quarantined_at = now(),
    last_error = 'quarantined by migration 0002: groups must be a non-empty, one-dimensional array with no NULL elements'
WHERE CASE
    WHEN array_ndims(groups) = 1
        THEN cardinality(groups) = 0 OR array_position(groups, NULL) IS NOT NULL
    ELSE TRUE
END;

-- Belt and braces for all writes after this migration: reject every array
-- shape the relay cannot decode, before it can become a poison head-of-line
-- row. `NOT VALID` deliberately skips only the scan of the malformed legacy
-- rows quarantined above; Postgres still enforces a NOT VALID CHECK on every
-- subsequent INSERT and UPDATE. That lets us preserve the original dead
-- letters for diagnosis without weakening the database boundary for new
-- rows.
--
-- This cannot catch a non-empty-but-malformed group *name* -- only
-- `Group::new` (Rust-side, at delivery time) knows the full grammar -- so the
-- relay-side check in `deliver_one` still handles that general case.
ALTER TABLE radis_outbox
    ADD CONSTRAINT radis_outbox_groups_decodable
    CHECK (
        CASE
            WHEN array_ndims(groups) = 1
                THEN cardinality(groups) > 0
                    AND array_position(groups, NULL) IS NULL
            ELSE FALSE
        END
    ) NOT VALID;

-- The relay's pending-row query now also excludes quarantined rows; rebuild
-- the partial index so it matches that filter exactly.
DROP INDEX IF EXISTS radis_outbox_pending;
CREATE INDEX radis_outbox_pending
    ON radis_outbox (created_at, id)
    WHERE delivered_at IS NULL AND quarantined_at IS NULL;
