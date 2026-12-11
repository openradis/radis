# `fullstack-postgres`

> **If application state commits, the delivery invalidation intent commits
> with it.**

A server-rendered article site — Axum, SQLx, Postgres, Askama — that exists
to demonstrate exactly one property. Editing an article runs **one**
transaction:

```text
POST /article/7/edit
     │
     ▼
┌─ BEGIN ─────────────────────────────────────────────┐
│  UPDATE articles SET title, body WHERE id = 7       │   application state
│  INSERT radis_outbox (groups)                       │   delivery intent
│      groups = {'article:7','articles:index'}        │
└─ COMMIT ────────────────────────────────────────────┘
     │
     │  ← both, or neither. Postgres decides once, for both.
     ▼
303 → /article/7            no network call has happened yet

── later. this process, or one that starts tomorrow ──────────────────

relay ── SELECT … WHERE delivered_at IS NULL ORDER BY created_at LIMIT 1
      ── POST http://edge/.well-known/radis/invalidate     (profile §5)
             Authorization: Bearer …
             Cache-Group-Invalidation: "article:7", "articles:index"
             RADIS-Invalidation-Origin: "https://shop.example"   (--app-origin)
      ── 204 ──▶ UPDATE radis_outbox SET delivered_at = now()
```

Everything below the `COMMIT` line can fail. A relay crash or an unreachable
edge leaves the committed intent available for a later attempt. The transaction
atomically records the edit and its delivery intent; retention still depends
on database durability and on preserving undelivered outbox rows.

## What this proves, and what it does not

**Demonstrates:** this example records each supported mutation and its
invalidation intent in one transaction, without holding that transaction open
across a network call or requiring the mutation to traverse the cache.
The walkthrough exercises delivery after relay restart. Eventual delivery
requires the relay to resume, the edge to become reachable, valid authorization
and a deliverable intent; permanent refusals require operator intervention.

**Does not prove — and does not claim:**

- *Promptness.* Between the commit and the delivery, the edge serves a stale
  representation, and it is right to: the application declared a shared
  lifetime and no invalidation has arrived. Durability is not immediacy.
  The window ends after successful delivery or another applicable freshness
  check; the outbox alone does not bound its duration or ensure future progress.
- *Exactly-once.* Delivery is at-least-once (see below). Duplicates are
  normal.
- *Multi-edge convergence.* One edge, deliberately, exactly as
  `spec/delivery-profile.md` §9 scopes it.

## Run it

```sh
# 1. a database, and nothing else
docker compose -f examples/fullstack-postgres/docker-compose.yml up -d --wait

# 2. the application (migrates and seeds on start)
cargo build -p fullstack-postgres -p radis-edge
DATABASE_URL=postgres://radis:radis@127.0.0.1:5432/radis \
cargo run -p fullstack-postgres -- \
    --edge-token demo-secret \
    --app-origin http://127.0.0.1:8080 \
    --admin-control          # mounts the relay pause/resume switch

# 3. a real edge in front of it
cargo run -p radis-edge -- \
    --listen 127.0.0.1:8080 --origin 127.0.0.1:3000 --auth-token demo-secret \
    --invalidate-origin http://127.0.0.1:8080
```

`--app-origin` and the edge's `--invalidate-origin` must name the same
origin: it is the URI origin under which clients actually address the edge
(`http://127.0.0.1:8080` above), not the application's own `--listen`
address — the edge is what stores content keyed by that origin, and
`RADIS-Invalidation-Origin` has to name the scope the edge will recognize
(delivery-profile §5.2.1, §7.2).

Then talk to `127.0.0.1:8080`. Or watch the whole story narrate itself:

```sh
./examples/fullstack-postgres/walkthrough.sh
```

Nine acts, about forty seconds: warm a cache through the edge, **stop the
relay**, commit an edit, look at Postgres holding the new article *and* an
undelivered invalidation intent, watch the edge still serving yesterday's
bytes, start the relay, watch the invalidation arrive on its own. It is
idempotent — it truncates the demo tables on start — and it cleans up after
itself.

### Configuration

| Flag | Environment | Default | Meaning |
| --- | --- | --- | --- |
| `--database-url <url>` | `DATABASE_URL` | *(required)* | Postgres connection URL. |
| `--listen <addr>` | `FULLSTACK_LISTEN` | `127.0.0.1:3000` | Application listen address. |
| `--edge-invalidate-url <url>` | `FULLSTACK_EDGE_INVALIDATE_URL` | `http://127.0.0.1:8080/.well-known/radis/invalidate` | The consumer's §5 endpoint. |
| `--edge-token <token>` | `FULLSTACK_EDGE_TOKEN` | *(empty — see below)* | Bearer credential (§5.4). |
| `--app-origin <origin>` | `FULLSTACK_APP_ORIGIN` | *(empty — see below)* | This application's own URI origin, sent as `RADIS-Invalidation-Origin` (§5.2.1). Configuration, not inference — see `relay::RelayConfig::origin`'s docs. |
| `--schema <name>` | `FULLSTACK_SCHEMA` | *(unset — `public`)* | Pin every connection to one schema. Used by the tests for isolation. |
| `--relay-poll-ms <ms>` | | `250` | Backstop poll of an empty outbox; a committing mutation wakes the relay directly. |
| `--relay-paused` | | off | Start the relay paused. |
| `--no-relay` | | off | Run no relay in this process. |
| `--admin-control` | | off | Mount `GET /admin/relay`, `POST /admin/relay/{pause,resume}`. |
| `--no-seed` | | off | Do not insert seed articles into an empty database. |

**Validated at startup, not at first use (FULLSTACK-OPS).** Whenever a
relay actually runs in this process (i.e. `--no-relay` is *not* given —
under `--no-relay` none of the four below is ever read, so none is
validated either), the process refuses to start rather than fail silently
or forever later:

- `--relay-poll-ms` must be at least 10 (`0`, or anything below that,
  polls an idle outbox often enough to look like — and cost like — a busy
  loop rather than a backstop; a committing mutation already wakes the
  relay directly, so the interval only matters when nothing else is
  happening);
- `--edge-invalidate-url` must be an absolute HTTP(S) URL with a host and
  exactly the path `/.well-known/radis/invalidate`, without userinfo, query
  or fragment. This catches misaddressed acknowledgments; it does not prove
  that the peer implements invalidation;
- `--edge-token` must be non-empty and usable as an HTTP `Authorization:
  Bearer <token>` value — the CLI's default is the empty string, which
  used to start successfully and then fail every delivery with a `401`
  the relay retries forever, never as a reason the process refused to
  start. Pass a real token, or `--no-relay` if this process should not
  deliver invalidations at all.
- `--app-origin` must be non-empty and a serializable URI origin
  (`scheme://host[:port]`, nothing else — no path, query, or userinfo).
  The CLI's default is the empty string: delivery-profile §5.2.1 requires
  every out-of-band invalidation to name its own scope, and there is no
  default to fall back to, so a missing or malformed value is a startup
  error rather than a `400` from every edge this relay ever talks to.

Programmatic `start` and `relay::run` also validate the relay's timing settings, origin,
endpoint and bearer credential before touching any outbox row. Invalid
static configuration stops the relay and leaves pending rows untouched;
correct the configuration and restart. The HTTP delivery helper is internal
to this example, so its no-redirect client policy cannot be bypassed by
passing an arbitrary client through the public example API.

## Delivery budgets and public origins

`--relay-request-timeout-ms` (or `FULLSTACK_RELAY_REQUEST_TIMEOUT_MS`) controls
one complete delivery attempt; its default remains 5000 ms for this single-edge
example. When pointing `--edge-invalidate-url` at radis-sync, choose a value above
`ceil(edge_count / max_edge_concurrency) * fanout.timeout_ms`, with transport
and scheduling headroom. For example, one wave at sync's 10000 ms default needs
more than 10000 ms at the producer, not this example's 5000 ms default. A timeout
preserves pending intent and may follow a successfully applied invalidation.
Changing the timeout does not supply durability or a completion guarantee.

Programmatic `RelayConfig::validate` applies the same 10 ms poll floor as the
CLI, requires positive request/backoff durations, `backoff_base <= backoff_max`,
and deadlines representable on the platform. Invalid configuration stops before
selecting a row. Backoff growth saturates before applying its configured cap.

The shipped mutations enqueue two fixed groups. When adapting `outbox::enqueue`
for larger sets, establish a **serialized event budget across every hop** before
committing the mutation: member counts, escaped Structured Fields value bytes,
field-name/framing overhead, other headers and front-proxy limits all count.
Sync's acceptance limit does not imply that its downstream proxy accepts the
same size; sync combines repeated group lines into one forwarded field. Bound
producer events below the smallest deployed limit and validate that budget in
the mutation transaction. Retain already-pending oversized intent for repair;
never discard or automatically quarantine a row because a remote hop returned
400/431 or sync returned 503. A deliberate split needs separate acknowledged
chunks and durable progress; no such chunking worker is installed here.

This example has one configured application origin. If both an apex hostname
and `www` serve cached content, they are distinct origins: either redirect to a
canonical hostname before caching, or retain and deliver a separate durable
intent for each served origin. Include scheme and port in this decision.
An acknowledgment for one origin never establishes delivery for another.

## Routes

| Route | Declaration |
| --- | --- |
| `GET /` | `public`, shared 60s, group `articles:index` |
| `GET /article/{id}` | `public`, browser 15s / shared 60s, group `article:{id}` |
| `GET /article/{id}/edit` | `no_store` — a form is not a representation to cache |
| `POST /article/{id}/edit` | `no_store`, **and no `Cache-Group-Invalidation`** |
| `GET /healthz` | `no_store` |

An edit names the article and index groups. The detail page renders only its
own article, so it does not join `articles:index`. The durability test warms
the detail page, index and an unrelated article before editing; it checks
that the first two refill and the unrelated article remains a cache hit.

### Why the `POST` does not piggyback

The sibling example, [`axum-site`](../axum-site/), answers its edit with
`Cache-Group-Invalidation` — RFC 9875's piggyback binding. That works
because the mutating request traversed the cache, so the response the cache
is looking at can name the groups.

This example deliberately does not, and the omission is the demonstration.
A piggybacked invalidation is delivered *only if* the mutation happened to
go through the edge, and *only if* the response happened to get back to it.
Neither is a property an application can promise about an admin tool, a
scheduled job, or an inbound webhook — and neither survives the edge being
down at that instant. The intent goes to the outbox instead, where it is
durable, and out-of-band delivery (profile §5) takes it from there.

Emitting both would be perfectly defensible in production — belt and braces.
It would also make this demonstration dishonest: you could not tell which
mechanism made the cache correct.

## Architecture

```text
                    ┌──────────────────────────────────────┐
   client ─────────▶│              radis-edge              │
                    │   cache · groups · §5 invalidate     │
                    └───────────┬──────────────▲───────────┘
                                │              │
                        origin  │              │  POST /.well-known/
                        request │              │  radis/invalidate
                                ▼              │
                    ┌──────────────────────────┴───────────┐
                    │        fullstack-postgres            │
                    │                                      │
   editor ─────────▶│  web ──▶ mutation ──▶ outbox         │
   (bypasses        │            │            │            │
    the edge)       │            ╰── ONE TX ──╯            │
                    │                                      │
                    │  relay ◀── reads rows ───────────────┤
                    │    │  the only HTTP client in the    │
                    │    ╰─ crate; never handed to the     │
                    │       modules above                  │
                    └───────────────┬──────────────────────┘
                                    │
                              ┌─────▼──────┐
                              │  Postgres  │  articles
                              │            │  radis_outbox
                              └────────────┘
```

| Module | Role |
| --- | --- |
| [`groups`](src/groups.rs) | the application's cache groups, as types |
| [`mutation`](src/mutation.rs) | **the transaction**: change an article, record its intent |
| [`outbox`](src/outbox.rs) | `radis_outbox`: enqueue (in a transaction), read, mark delivered, quarantine |
| [`relay`](src/relay.rs) | the delivery task — the only HTTP client in the crate |
| [`web`](src/web.rs) | routes, templates, `Delivery` declarations |
| [`db`](src/db.rs) | pool, migrations, seed, read queries |

### The schema

```sql
CREATE TABLE radis_outbox (
    groups         text[]      NOT NULL,   -- the payload: opaque group names
    id             bigserial   PRIMARY KEY,
    created_at     timestamptz NOT NULL DEFAULT now(),
    delivered_at   timestamptz,            -- NULL until the edge accepted it
    attempts       integer     NOT NULL DEFAULT 0,
    last_error     text,
    quarantined_at timestamptz             -- NULL unless locally invalid
);
```

Seven columns (the first six from `0001`, `quarantined_at` added by `0002`
— see "Dead-letter visibility" above), one partial index on the pending
rows, and no generic event bus. The row carries **the group names
themselves**, not a foreign key back
to `articles`. That is deliberate: by the time the relay runs, the article
may have been edited twice more, and re-reading it would answer a different
question than the one that was asked. A row here is a fact about a commit
that already happened — *these groups must be invalidated, because this
transaction committed* — and it stays true no matter what happens to the
application state afterwards.

## Typed groups, and the principle underneath them

```rust
pub struct ArticleId(pub i64);
pub struct ArticleIndex;

impl IntoGroup for ArticleId {
    fn into_group(self) -> Group {
        Group::new(format!("article:{}", self.0)).expect("well-formed group")
    }
}
```

Every group name this crate emits is built in [`src/groups.rs`](src/groups.rs)
— on `Cache-Groups`, into the outbox, and onto the wire as
`Cache-Group-Invalidation`. There is no `format!("article:{id}")` anywhere
else, and a test (`group_names_are_built_only_in_the_groups_module`) fails
the build if one appears.

This buys one place where the naming convention lives, and typos that are
compile errors. It buys nothing else. On the wire a group is an opaque
string (RFC 9875); `ArticleId(7).into_group()` and the literal `"article:7"`
are indistinguishable to any cache. **Typed construction, not typed
caching** — `radis-core`'s own docs are explicit about this, and this
example does not oversell it either.

### The database dependency graph is not the cache dependency graph

The mutation names its invalidation set explicitly:

```rust
let groups = vec![ArticleId(id).into_group(), ArticleIndex.into_group()];
```

Nothing infers that from the schema, and nothing should. It is tempting —
the tables are right there, the foreign keys are right there, and "invalidate
everything that joins to this row" sounds like it would be both automatic and
safe. It is neither:

- **The database graph is too small.** `articles:index` has no foreign key
  to `articles`; it is a *page* that happens to render some titles. A
  schema-driven rule would never invalidate it, and the index would go
  quietly wrong.
- **The database graph is also too large.** Rows join to each other for
  reasons that have nothing to do with what any page renders. Following them
  would invalidate representations that did not change — and under RADIS an
  invalidated entry is not merely refreshed, it becomes *unservable until
  revalidated*, including under `stale-if-error`. Over-invalidation is not a
  free safety margin; it is an availability cost paid during an outage.
- **The two graphs answer different questions.** The schema knows how data
  is *stored*. The cache needs to know which *representations* a change makes
  wrong. Only the application knows that, and only at the moment it makes the
  change.

So the invalidation set is application code, written by the person who knows
why the edit matters, next to the edit. RADIS never derives groups from
database structure, and a version of RADIS that did would be guessing in a
place where guessing is expensive.

## Why no network call can happen inside the transaction

The classic failure this pattern exists to prevent is the *convenient*
version of the edit handler:

```rust
// the version this example makes unwritable
let mut tx = pool.begin().await?;
update_article(&mut tx, id, &edit).await?;
edge_client.invalidate(&groups).await?;   // ← inside the transaction
tx.commit().await?;
```

That code holds a database transaction — with its locks, its connection, and
its share of the pool — open across a round trip to a service that may be
slow, unreachable, or lying. Under load it converts an edge hiccup into
database connection exhaustion. And it is still *wrong* even when it works:
if the `commit` then fails, the cache has been invalidated for an edit that
never happened.

Here that call has nowhere to be written from:

```rust
pub async fn edit_article(
    tx: &mut PgTransaction<'_>,
    id: i64,
    edit: &ArticleEdit,
) -> sqlx::Result<Option<StagedEdit>>
```

The transaction and the new content are the function's entire capability
set. It is handed no HTTP client, no edge URL, no bearer token, and no
handle to the relay. `src/mutation.rs` and `src/outbox.rs` import `sqlx` and
`radis_core` and nothing else; the one `reqwest::Client` in the crate is
built inside `relay::run` and never leaves it. Adding the dangerous call
means first widening that signature or adding an import — a change a
reviewer sees.

Three tests in [`tests/structure.rs`](tests/structure.rs) hold that line:
`the_transactional_modules_cannot_reach_the_network`,
`the_mutation_takes_a_transaction_and_nothing_that_could_deliver`, and
`only_the_relay_holds_an_http_client`. They are greps, and they say so —
what earns them their place is that they are greps the build runs, at the
seam, with the reason attached, instead of a paragraph in a README that a
future change contradicts silently.

## At-least-once, and what a duplicate costs

The relay marks a row delivered *after* the edge has already accepted the
invalidation, in a **separate** transaction:

```text
    POST …/invalidate ──▶ 204          ← the edge has now applied it
    ╎
    ╎  ← crash here, and the row is still pending
    ╎
    UPDATE radis_outbox SET delivered_at = now()
```

Crash in that window and the next start delivers the same invalidation
again. That is not a defect being tolerated; it is the correct choice of the
two available:

- **At-least-once** costs a duplicate invalidation. Invalidating a group
  that is already invalidated is logically idempotent. Repeated deliveries
  still cost requests and can invalidate representations refilled between
  attempts, causing additional origin work on later reads.
- **At-most-once** — mark first, then deliver — would silently *drop*
  invalidations, leaving a cache serving content the origin has already
  disavowed. That is the failure mode the whole delivery profile exists to
  prevent.

Closing the window entirely would need a distributed transaction with the
edge, which is a large amount of machinery to buy a property nobody needs.
[`tests/durability.rs`](tests/durability.rs) exercises the duplicate on
purpose by un-marking a delivered row and having the actual relay deliver it
three more times. Each replay must reach the edge and be acknowledged before
the row is marked delivered again.

## Dead-letter visibility

`next_pending` always returns the *oldest* undelivered row. That is correct
for an ordinary delivery failure — an unreachable edge, a timeout, a wrong
credential — because retrying it is exactly right and the row must stay at
the head of the queue so nothing is delivered out of order. It is wrong for
a row that is **locally invalid**: a `groups` array the relay cannot decode,
an empty array, or a group name
[`radis_core::Group::new`](../../crates/radis-core/src/group.rs) rejects.
Retrying that row can never succeed — no edge, however healthy, changes the
answer — and until this was fixed it would sit at the head of the queue and
be retried forever, silently blocking every row committed after it. That is
finding EXAMPLE-02 from the project's internal pre-launch audit, and here is
the fix, in two layers:

1. **A database-level guard.** Migration `0002_outbox_quarantine.sql` adds a
   nullable `quarantined_at timestamptz` column, quarantines legacy 0001 rows
   whose arrays are empty, contain `NULL`, or are multidimensional, and adds
   `radis_outbox_groups_decodable`. That `CHECK` refuses every such shape on
   subsequent writes. It is added `NOT VALID`: in Postgres that skips the
   one-time scan of the preserved legacy dead letters but still enforces the
   constraint on every later `INSERT` and `UPDATE`. `0001` is never edited to
   do this — an applied migration's checksum is sealed (see
   "Runtime-checked queries only", below) — so this arrives as a second
   migration instead.
2. **A relay-level classification.** `relay::DeliveryError::is_locally_invalid`
   distinguishes *this row can never be delivered*
   (`Malformed`/`Empty` — a fact about the row, discovered with no network
   call) from *this attempt did not succeed*
   (`Transport`/`Rejected` — a fact about this attempt, which the next one
   might resolve). Only the first kind is quarantined
   (`outbox::quarantine`, setting `quarantined_at`); the second kind still
   goes through `outbox::record_failure` and keeps retrying forever, exactly
   as the durability law requires — quarantine only ever applies to rows
   that are wrong on their own terms, never to rows that simply haven't
   reached the edge yet.

Malformed static origins and endpoint settings are configuration errors,
not poison rows. They are rejected before row selection and never justify
quarantine. `tests/quarantine.rs` includes a corrected-restart regression:
valid pending intentions stay untouched under a bad origin and are delivered
after the origin configuration is repaired.

`outbox::next_pending` (and the index behind it) exclude quarantined rows,
so a poisoned row stops blocking delivery the moment it is quarantined —
everything committed after it keeps flowing.

A quarantined row does not disappear; it becomes a **dead letter**, visible
to an operator:

```sql
SELECT id, groups, attempts, last_error, quarantined_at
FROM radis_outbox
WHERE quarantined_at IS NOT NULL
ORDER BY quarantined_at DESC;
```

For a normally-shaped array whose *group name* fails validation, the same
data is available in-process via `outbox::quarantined(&pool)` (a
`Vec<QuarantinedIntent>`) and `outbox::is_quarantined(&pool, id)`, which
[`tests/quarantine.rs`](tests/quarantine.rs) exercises directly. A malformed
legacy Postgres array cannot be represented as `Vec<String>` by definition,
so inspect those migration-created dead letters with the SQL above. The
relay also logs quarantine loudly to stderr the moment it happens:

```text
relay: QUARANTINED intent 7 — locally invalid and will never be
deliverable: stored group name is not well-formed: "\u{7f}bad". See the
README's "Dead-letter visibility".
```

A quarantined row is a corruption/bug signal, not a normal operating state
— this application's own `mutation::edit_article` can never produce one,
because it only ever calls `outbox::enqueue` with already-validated
[`Group`](../../crates/radis-core/src/group.rs)s. Seeing one means something
outside this crate wrote directly to `radis_outbox`, or an earlier version
of this application had a bug. There is no code path here that clears
`quarantined_at` automatically — an operator decides, by hand, whether to
fix the row's `groups` and clear the column, or to accept that the
invalidation it named is simply lost.

## One relay, on purpose

`next_pending` is a plain `SELECT … ORDER BY created_at, id LIMIT 1`. No
`FOR UPDATE SKIP LOCKED`, no lease column, no worker identity. Two relays
against this schema would deliver the same rows twice — which, given
at-least-once, is *safe* but wasteful.

The production shape is well known and deliberately not built here:

```sql
-- what a multi-worker version would do, and this example does not
SELECT id, groups FROM radis_outbox
 WHERE delivered_at IS NULL
 ORDER BY created_at, id
   FOR UPDATE SKIP LOCKED
 LIMIT 1;
```

…or a lease column (`claimed_by`, `claimed_until`) if the delivery outlives
what you want to hold a row lock for. Both are a few lines. Neither is here,
because adding them would put concurrency machinery in the foreground of an
example whose subject is a transaction boundary, and because one relay is
genuinely enough: this is a producer-side reliability pattern, not a
throughput problem. `--no-relay` plus a second process is the deployment
split; scaling *that* out is where `SKIP LOCKED` starts earning its keep.

## Runtime-checked queries only

Every query is `sqlx::query` / `sqlx::query_as` with bound parameters —
never `sqlx::query!`. The workspace therefore builds with no `DATABASE_URL`
set and no checked-in `.sqlx` metadata directory, on a machine with no
Postgres at all. `no_compile_time_query_macros_anywhere` in
`tests/structure.rs` asserts it rather than trusting it. (`sqlx`'s `macros`
feature is enabled for exactly one macro — `sqlx::migrate!`, which lives
behind it — and for nothing else.)

Migrations are checked in under [`migrations/`](migrations/) and embedded at
compile time; the application runs them on start, so there is no separate
migrate step to forget.

## Tests

```sh
cargo test -p fullstack-postgres                       # unit/structure tests; DB tests skip
FULLSTACK_PG_TESTS=1 cargo test -p fullstack-postgres  # everything
```

The Postgres-dependent tests are **skipped, loudly** unless `DATABASE_URL`
is set or `FULLSTACK_PG_TESTS=1`, so a plain `cargo test --workspace` on a
machine with no database stays green and fast. Each test gets its own
Postgres schema, dropped and recreated at setup, so they run in parallel and
re-running the suite does not depend on what the last run left behind.

| Test | Asserts |
| --- | --- |
| `a_commit_makes_the_article_and_the_intent_durable_together` | after `COMMIT`: the article changed **and** an undelivered intent exists, naming the declared groups |
| `a_rollback_loses_the_article_and_the_intent_together` | after `ROLLBACK`: the article is untouched **and** there is no intent — an invalidation for an edit that never happened would evict correct content for nothing |
| `no_such_article_stages_no_intent` | no state change ⇒ no intent |
| `every_committed_edit_records_its_own_intent` | two edits, two rows; nothing is coalesced away on the producer side |
| **`delivery_can_be_delayed_and_the_invalidation_still_arrives`** | **the headline** — warm a real edge, pause the relay, commit an edit; the DB has both writes and the edge still serves the old bytes on a `hit`; resume; `delivered_at` is set and the next request is a `fwd=miss` carrying the *new* representation |
| `repeated_intent_delivery_remains_acknowledged_and_logically_idempotent` | three replays through the actual relay each move the edge's invalidation counter, become marked delivered, and leave a later read returning the current representation |
| `an_unreachable_edge_leaves_the_intent_pending_with_a_diagnosis` | the edit commits even though the edge is unreachable; the relay retries and records `attempts` and `last_error` |
| **`legacy_malformed_arrays_are_quarantined_before_the_stronger_check_is_added`** | **the upgrade regression** — apply only 0001, insert empty, NULL-element, and multidimensional arrays, then apply 0002; all legacy poison rows are quarantined, all three shapes are rejected on later writes, and a valid row behind them remains processable |
| `an_empty_groups_array_is_rejected_by_the_database` | `INSERT`ing a row with zero groups violates the `0002` `CHECK` constraint |
| **`a_poison_row_is_quarantined_and_does_not_block_later_rows`** | **the head-of-line fix** — a locally-invalid row committed first is quarantined, not retried forever, and both rows committed after it are still delivered; the quarantined row is visible via `outbox::quarantined`/`is_quarantined` with a diagnosis in `last_error` |
| `an_unreachable_edge_never_quarantines_a_well_formed_row` | quarantine is for local invalidity only — a row that simply cannot reach the edge stays pending and un-quarantined through several failed attempts |
| `a_bad_relay_origin_preserves_pending_rows_for_a_corrected_restart` | a malformed static origin stops before touching a valid row; a corrected restart delivers it without restoring a dead letter |
| `the_transactional_modules_cannot_reach_the_network` | `mutation` and `outbox` mention no HTTP machinery in code |
| `the_mutation_takes_a_transaction_and_nothing_that_could_deliver` | `edit_article`'s signature takes `&mut PgTransaction` and nothing deliverable |
| `only_the_relay_holds_an_http_client` | exactly one module in the crate may talk to the edge |
| `no_compile_time_query_macros_anywhere` | no `sqlx::query!` in `src/` or `tests/` |
| `group_names_are_built_only_in_the_groups_module` | no hand-written group strings outside `groups.rs` |

The delivery tests run a real `radis-edge` as a child process — the same way
`tools/radis-check`'s self-test does, down to shutting it down with SIGINT
(pingora's fast-shutdown signal) and asserting the listen port is bindable
again afterwards, so a failing test cannot leave an orphan behind.

## Extraction review

> **What, if anything, is sufficiently generic here to extract later?**

Almost nothing, and nothing now.

**The one genuinely RADIS-specific primitive** that is independent of SQLx,
Postgres, and outboxes entirely is the §5 delivery call itself: given an
endpoint URL, a credential, the application's own configured origin, and a
`&[Group]`, produce the `Cache-Group-Invalidation` and
`RADIS-Invalidation-Origin` field values through `radis_http`, `POST` them,
and classify the answer as *accepted* / *rejected* / *unreachable*. In this
crate that is `relay::invalidation_header_value` and
`relay::origin_header_value` plus `relay::deliver_intent` — well under fifty
lines, of which the interesting half is already
`radis_http::cache_group_invalidation_value`. Every RADIS producer that
invalidates out of band writes those lines, whatever its storage looks
like.

It is still not extracted, for three reasons:

1. **One caller.** A shape derived from a single use is a guess. The retry
   policy, the credential handling, and the error taxonomy would all be
   invented rather than observed.
2. **It would put an HTTP client in the workspace's producer path.**
   `radis-core` has zero non-`std` dependencies and `radis-http` does no I/O,
   deliberately (`docs/ARCHITECTURE.md` §2). A §5 client belongs in neither,
   so extracting it means a *new crate* — and "one more crate" is a
   permanent decision bought with about thirty lines of savings.
3. **The interesting part is not the reusable part.** What makes this example
   worth reading is the transaction boundary and what sits on either side of
   it. Shipping the easy half as a library and leaving the hard half as
   prose would invert that.

**What looked tempting and is deliberately staying here:**

- **A `radis-outbox` crate.** The outbox table, `enqueue`-inside-a-transaction,
  the relay loop. It is tempting because it is the part with a name. But it
  is bound to SQLx and Postgres at every line, it would have to grow options
  for claiming strategy, backoff, batching, and schema naming before it was
  usable by a second application — and none of those are RADIS concerns. It
  would be an outbox library that happens to carry group names, competing
  with several that already exist.
- **A generic "transactional delivery intent" trait.** An abstraction over
  "record an intent in whatever transaction you have" needs a transaction
  abstraction, which is a database-library problem, not a delivery-contract
  problem.
- **Group derivation from the schema.** See above. Not tempting once stated,
  extremely tempting while writing the code.

The honest recommendation: revisit after a *second* producer implementation —
ideally in another language, so that what gets extracted is a paragraph of
spec rather than a Rust trait. If the answer turns out to be a
thirty-line HTTP call, the spec's §5 already describes it completely, and
that may be the right amount of "library" for it.

## What is not here

- **No `radis-db` / `radis-orm` / `radis-sqlx` / `radis-outbox` crate.** The
  outbox lives in this example, on purpose. RADIS is a delivery contract, not
  a persistence framework.
- **No new wire semantics.** The relay speaks the existing §5 endpoint with
  the existing `Cache-Group-Invalidation` and `RADIS-Invalidation-Origin`
  fields, built by the existing codec. The outbox is a *producer-side
  reliability pattern* around an unchanged contract; Consumer Profile 0.1
  conformance is untouched by everything in this directory.
- **No multi-edge fan-out.** One `--edge-invalidate-url`. Delivering one
  intent to several edges is a loop and a per-edge `delivered_at`, and it is
  out of scope for the profile (spec §9).
