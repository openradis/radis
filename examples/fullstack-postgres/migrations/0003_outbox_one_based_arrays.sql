-- Migration 0002 refuses empty, NULL-bearing and multidimensional arrays,
-- but a non-empty, one-dimensional, NULL-free array can still be
-- undecodable: sqlx decodes `Vec<String>` only from an array whose lower
-- bound is 1, while Postgres accepts any lower bound ('[0:0]={a}', or
-- `groups[0] := ...` on a one-based array). Such a row at the head of the
-- pending queue makes `next_pending` fail on every poll and blocks every
-- row behind it. Quarantine legacy rows of that shape, then refuse it for
-- every later write, exactly as 0002 does for the other shapes.
UPDATE radis_outbox
SET quarantined_at = now(),
    last_error = 'quarantined by migration 0003: groups must be a one-based array'
WHERE quarantined_at IS NULL
  AND array_ndims(groups) = 1
  AND array_lower(groups, 1) <> 1;

ALTER TABLE radis_outbox
    ADD CONSTRAINT radis_outbox_groups_one_based
    CHECK (array_lower(groups, 1) = 1) NOT VALID;
