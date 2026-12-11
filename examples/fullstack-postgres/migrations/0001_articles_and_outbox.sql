-- Application state and delivery intent live in the same database, on
-- purpose: that is the only thing that makes them committable together.
--
-- Nothing here is a generic event bus. `radis_outbox` holds exactly what an
-- out-of-band RADIS invalidation needs (delivery-profile §5.2: the intent is
-- carried by the `Cache-Group-Invalidation` header, so the group names *are*
-- the payload) plus the bookkeeping a retrying relay needs.

CREATE TABLE IF NOT EXISTS articles (
    id         bigserial   PRIMARY KEY,
    title      text        NOT NULL,
    body       text        NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS radis_outbox (
    -- The group names to invalidate, captured at mutation time. Delivery
    -- never re-reads `articles` to work out what to invalidate: by the time
    -- the relay runs, the row it would consult may have changed again, and
    -- the intent recorded here is a fact about a commit that already
    -- happened.
    groups       text[]      NOT NULL,

    id           bigserial   PRIMARY KEY,
    created_at   timestamptz NOT NULL DEFAULT now(),
    -- NULL until the edge has accepted this invalidation (2xx). Set in a
    -- *separate* transaction from the one that created the row, which is
    -- precisely why delivery is at-least-once: a crash between the edge's
    -- acceptance and this UPDATE committing replays the invalidation on
    -- restart. Invalidation is idempotent at the cache, so a replay is
    -- normal, not a defect.
    delivered_at timestamptz,
    attempts     integer     NOT NULL DEFAULT 0,
    last_error   text
);

-- The relay's only query: oldest undelivered row. A partial index keeps that
-- lookup proportional to the backlog rather than to history.
CREATE INDEX IF NOT EXISTS radis_outbox_pending
    ON radis_outbox (created_at, id)
    WHERE delivered_at IS NULL;
