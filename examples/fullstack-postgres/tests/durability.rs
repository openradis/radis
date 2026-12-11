//! The headline: losing the process between `COMMIT` and delivery loses
//! nothing.
//!
//! These tests stand up the whole slice — Postgres, the application, the
//! relay, and a real `radis-edge` child process in front of it — and then
//! take the delivery mechanism away at the worst possible moment.
//!
//! Needs Postgres; see `tests/support/mod.rs` for how to enable it.

mod support;

use std::time::Duration;

use fullstack_postgres::config::{Config, RelayStartup};
use fullstack_postgres::relay::RelayConfig;
use fullstack_postgres::{App, start};
use support::{Edge, TestDb, client, get};

/// Everything a durability test needs, wired together.
struct Slice {
    db: TestDb,
    app: App,
    edge: Edge,
    http: reqwest::Client,
}

impl Slice {
    /// `http://<edge>/article/<id>` — the URL a *client* uses.
    fn article_via_edge(&self, id: i64) -> String {
        format!("{}/article/{id}", self.edge.base)
    }

    /// `http://<app>/article/<id>/edit` — the URL an admin tool uses, which
    /// deliberately never touches the edge.
    fn edit_at_origin(&self, id: i64) -> String {
        format!("http://{}/article/{id}/edit", self.app.addr)
    }

    /// How many (event, group) pairs the edge has applied so far.
    async fn edge_invalidations(&self) -> u64 {
        let url = format!("{}/.well-known/radis/status", self.edge.base);
        let (_, _, body) = get(&self.http, &url).await;
        // The status shape is a fixed, whitespace-free contract with the demo
        // tooling (`edge/radis-edge/README.md`), so this needs no JSON parser.
        let key = "\"invalidations\":";
        let start = body.find(key).expect("status names invalidations") + key.len();
        body[start..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .expect("a number")
    }
}

/// Stand the whole slice up. The edge's port is chosen first, because the
/// relay has to be told where to deliver before the application starts, and
/// the edge has to be told where the application is after it binds.
///
/// `edge_bin` is the path [`support::edge_binary`] resolved; callers check
/// that it is `Some` (and skip loudly if not) before calling this.
async fn stand_up(name: &str, start_paused: bool, edge_bin: &std::path::Path) -> Slice {
    let db = TestDb::fresh(name).await;

    let edge_port = support::free_port();
    let relay_config = RelayConfig {
        invalidate_url: format!("http://127.0.0.1:{edge_port}/.well-known/radis/invalidate"),
        token: support::EDGE_TOKEN.to_owned(),
        // Must match the `--invalidate-origin` allowlist `Edge::spawn`
        // configures the child edge with — both are `http://127.0.0.1:<the
        // edge's own port>`, the origin every article GET in this suite
        // also addresses the edge under (see `Edge::spawn`'s docs).
        origin: format!("http://127.0.0.1:{edge_port}"),
        poll_interval: Duration::from_millis(50),
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_millis(500),
        request_timeout: Duration::from_secs(5),
    };

    let app = start(Config {
        database_url: TestDb::url(),
        listen: "127.0.0.1:0".to_owned(),
        schema: Some(db.schema.clone()),
        seed: false,
        admin_control: false,
        relay: Some(RelayStartup {
            config: relay_config,
            start_paused,
        }),
    })
    .await
    .expect("the application starts");

    let edge = Edge::spawn(edge_bin, edge_port, app.addr);
    edge.wait_until_ready(Duration::from_secs(60)).await;

    Slice {
        db,
        app,
        edge,
        http: client(),
    }
}

/// `POST /article/{id}/edit` straight at the application, bypassing the edge
/// entirely — the shape of an admin tool, a cron job, or a webhook.
async fn edit_at_origin(slice: &Slice, id: i64, title: &str, body: &str) {
    let form = format!("title={}&body={}", encode(title), encode(body));
    let response = slice
        .http
        .post(slice.edit_at_origin(id))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form)
        .send()
        .await
        .expect("the edit request completes");
    assert_eq!(
        response.status().as_u16(),
        303,
        "the edit redirects to the article"
    );
    assert_eq!(
        response
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store"),
        "a mutation response is never cacheable"
    );
    assert!(
        response.headers().get("cache-group-invalidation").is_none(),
        "this example deliberately does not piggyback: the intent went to \
         the outbox, not to a header the edge may never see"
    );
}

/// Minimal `application/x-www-form-urlencoded` escaping, so the tests need no
/// extra dependency.
fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".to_owned(),
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// **Test 3 — the headline.** Delivery can be delayed arbitrarily, and
/// nothing is lost.
///
/// Warm a representation through a real edge, stop the relay, commit an
/// edit, and observe the honest intermediate state: the database has both the
/// new article *and* a pending invalidation intent, while the edge is still
/// serving the old bytes without consulting anyone. Then start the relay and
/// watch the invalidation arrive on its own.
///
/// The pause stands in for every way a delivery process can be missing —
/// crashed, redeploying, partitioned from the edge, or simply not scheduled
/// yet. None of them can lose the invalidation, because it is a committed row
/// in the same database as the edit that requires it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delivery_can_be_delayed_and_the_invalidation_still_arrives() {
    if support::database_url().is_none() {
        return;
    }
    let Some(edge_bin) = support::edge_binary() else {
        return;
    };
    let mut slice = stand_up("delayed_delivery", true, &edge_bin).await;
    let id = slice.db.insert_article("before", "the original body").await;
    let unrelated_id = slice.db.insert_article("unrelated", "unchanged body").await;
    let url = slice.article_via_edge(id);
    let index_url = format!("{}/", slice.edge.base);
    let unrelated_url = slice.article_via_edge(unrelated_id);

    // ── warm the edge ────────────────────────────────────────────────────
    let (status, cache_status, body) = get(&slice.http, &url).await;
    assert_eq!(status, 200);
    assert!(body.contains("the original body"), "{body}");
    assert!(cache_status.contains("fwd=miss"), "{cache_status}");
    // Streamed headers cannot report admission that has not happened yet.
    // Prove storage by reading the completed response again below.
    assert!(!cache_status.contains("stored"), "{cache_status}");

    let (status, cache_status, cached_body) = get(&slice.http, &url).await;
    assert_eq!(status, 200);
    assert_eq!(cached_body, body);
    assert!(
        cache_status.contains("hit"),
        "the second request must be served from the edge: {cache_status}"
    );

    // Warm the index and another article before the edit. This proves both
    // selective invalidation and an actual index refill, not a first read.
    for (other_url, expected) in [(&index_url, "before"), (&unrelated_url, "unchanged body")] {
        let (status, cache_status, body) = get(&slice.http, other_url).await;
        assert_eq!(status, 200);
        assert!(body.contains(expected), "{body}");
        assert!(cache_status.contains("fwd=miss"), "{cache_status}");
        assert!(!cache_status.contains("stored"), "{cache_status}");
        let (status, cache_status, cached_body) = get(&slice.http, other_url).await;
        assert_eq!(status, 200);
        assert_eq!(cached_body, body);
        assert!(cache_status.contains("hit"), "{cache_status}");
    }

    // ── the relay is not running ─────────────────────────────────────────
    assert!(!slice.app.relay.is_running());

    // ── commit an edit that the edge cannot possibly learn about ─────────
    edit_at_origin(&slice, id, "after", "the edited body").await;

    // The application state changed …
    assert_eq!(
        slice.db.article(id).await,
        ("after".to_owned(), "the edited body".to_owned())
    );
    // … and so did the delivery intent, in the same commit, still pending.
    let outbox = slice.db.outbox().await;
    assert_eq!(outbox.len(), 1, "{outbox:?}");
    let (intent_id, groups, delivered) = outbox.into_iter().next().unwrap();
    assert_eq!(
        groups,
        vec![format!("article:{id}"), "articles:index".into()]
    );
    assert!(
        !delivered,
        "nothing can have delivered it: the relay is paused"
    );

    // ── and the edge is still serving the pre-edit representation ────────
    // This is correct, not a bug: no invalidation has been delivered, and a
    // fresh entry is a promise the application made.
    let (status, cache_status, body) = get(&slice.http, &url).await;
    assert_eq!(status, 200);
    assert!(
        body.contains("the original body"),
        "the edge should still hold the old bytes: {body}"
    );
    assert!(
        cache_status.contains("hit"),
        "and should not have asked the origin: {cache_status}"
    );

    // ── start delivering ─────────────────────────────────────────────────
    let before = slice.edge_invalidations().await;
    slice.app.relay.resume();
    slice
        .db
        .await_delivered(intent_id, Duration::from_secs(20))
        .await;
    assert_eq!(
        slice.edge_invalidations().await,
        before + 2,
        "one event naming two groups counts as two (event, group) pairs"
    );

    // ── the updated article is now what a client gets ────────────────────
    let (status, cache_status, body) = get(&slice.http, &url).await;
    assert_eq!(status, 200);
    assert!(
        body.contains("the edited body"),
        "after delivery the edge must serve the new representation: {body}"
    );
    assert!(
        !body.contains("the original body"),
        "and not the pre-invalidation one: {body}"
    );
    assert!(
        cache_status.contains("fwd=miss"),
        "it had to be refetched, not served from the invalidated entry: {cache_status}"
    );

    // The warmed index belongs to `articles:index`, which the same intent
    // named. It must refill, while the unrelated article stays reusable.
    let (status, cache_status, index) = get(&slice.http, &index_url).await;
    assert_eq!(status, 200);
    assert!(index.contains("after"), "{index}");
    assert!(!index.contains(">before<"), "{index}");
    assert!(cache_status.contains("fwd=miss"), "{cache_status}");

    let (status, cache_status, body) = get(&slice.http, &unrelated_url).await;
    assert_eq!(status, 200);
    assert!(body.contains("unchanged body"), "{body}");
    assert!(
        cache_status.contains("hit"),
        "editing a different article must not invalidate this response: {cache_status}"
    );

    slice.edge.interrupt_and_wait(Duration::from_secs(10)).await;
}

/// **Test 4 — at-least-once is safe.** The same logical invalidation
/// delivered twice is accepted twice and corrupts nothing.
///
/// This matters because the relay marks a row delivered *after* the edge has
/// already accepted it. A crash in that window replays the invalidation on
/// restart, so duplicate delivery is not an edge case to be avoided — it is
/// the normal consequence of the design, exercised here by un-marking a
/// delivered row and letting the actual relay deliver it three more times.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeated_intent_delivery_remains_acknowledged_and_logically_idempotent() {
    if support::database_url().is_none() {
        return;
    }
    let Some(edge_bin) = support::edge_binary() else {
        return;
    };
    let mut slice = stand_up("duplicate_delivery", false, &edge_bin).await;
    let id = slice.db.insert_article("before", "the original body").await;
    let url = slice.article_via_edge(id);

    let (_, _, body) = get(&slice.http, &url).await;
    assert!(body.contains("the original body"), "{body}");

    edit_at_origin(&slice, id, "after", "the edited body").await;
    let outbox = slice.db.outbox().await;
    let (intent_id, _, _) = outbox.into_iter().next().expect("one intent");
    slice
        .db
        .await_delivered(intent_id, Duration::from_secs(20))
        .await;

    let (_, _, body) = get(&slice.http, &url).await;
    assert!(body.contains("the edited body"), "{body}");

    // Each replay uses the supported relay path and its no-redirect client.
    // This restores the state left by a crash after acknowledgment but
    // before recording delivered_at. The first replay invalidates the
    // representation refilled above; later repeats find it already invalid.
    for round in 1..=3 {
        let before = slice.edge_invalidations().await;
        slice.app.relay.pause();
        slice.db.clear_delivery(intent_id).await;
        slice.app.relay.resume();
        slice
            .db
            .await_delivered(intent_id, Duration::from_secs(20))
            .await;
        assert_eq!(
            slice.edge_invalidations().await,
            before + 2,
            "replay {round} must reach the edge and apply both group invalidations"
        );
    }

    // ── the application invariant is intact ──────────────────────────────
    let (status, _, body) = get(&slice.http, &url).await;
    assert_eq!(status, 200);
    assert!(
        body.contains("the edited body"),
        "a replayed invalidation must leave the client with the current \
         representation, not an error and not a stale one: {body}"
    );

    // And the outbox is a truthful ledger again: one row, delivered.
    let outbox = slice.db.outbox().await;
    assert_eq!(outbox.len(), 1);
    assert!(outbox[0].2, "delivered");

    slice.edge.interrupt_and_wait(Duration::from_secs(10)).await;
}

/// A delivery that cannot reach the edge is recorded and retried, not lost.
///
/// The complement to the tests above: the relay's failure path has to leave
/// the row pending, or "at-least-once" is a claim with no mechanism behind
/// it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreachable_edge_leaves_the_intent_pending_with_a_diagnosis() {
    if support::database_url().is_none() {
        return;
    }
    let db = TestDb::fresh("unreachable_edge").await;

    // A port nothing is listening on.
    let dead_port = support::free_port();
    let app = start(Config {
        database_url: TestDb::url(),
        listen: "127.0.0.1:0".to_owned(),
        schema: Some(db.schema.clone()),
        seed: false,
        admin_control: false,
        relay: Some(RelayStartup {
            config: RelayConfig {
                invalidate_url: format!(
                    "http://127.0.0.1:{dead_port}/.well-known/radis/invalidate"
                ),
                token: support::EDGE_TOKEN.to_owned(),
                // Nothing is listening on `dead_port`, so no allowlist ever
                // sees this value; it only has to be well-formed so the
                // failure this test pins is a transport failure, not a
                // locally-invalid config.
                origin: "https://shop.example".to_owned(),
                poll_interval: Duration::from_millis(50),
                backoff_base: Duration::from_millis(25),
                backoff_max: Duration::from_millis(100),
                request_timeout: Duration::from_secs(2),
            },
            start_paused: false,
        }),
    })
    .await
    .expect("the application starts");

    let id = db.insert_article("before", "the original body").await;
    let http = client();
    let form = "title=after&body=the+edited+body";
    let response = http
        .post(format!("http://{}/article/{id}/edit", app.addr))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form)
        .send()
        .await
        .expect("the edit completes");
    assert_eq!(response.status().as_u16(), 303);

    // The edit committed even though the edge is unreachable: the mutation
    // path never talks to the edge, so it cannot be blocked by it.
    assert_eq!(
        db.article(id).await,
        ("after".to_owned(), "the edited body".to_owned())
    );

    // The relay keeps failing, and says why.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let row: Option<(bool, i32, Option<String>)> = sqlx::query_as(
            "SELECT delivered_at IS NOT NULL, attempts, last_error FROM radis_outbox",
        )
        .fetch_optional(&db.pool)
        .await
        .expect("read the outbox");
        let (delivered, attempts, last_error) = row.expect("the intent exists");
        assert!(!delivered, "there is nothing there to deliver to");
        if attempts >= 2 {
            let last_error = last_error.expect("a failure is recorded, not swallowed");
            assert!(
                last_error.contains("could not reach the invalidation endpoint"),
                "{last_error}"
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the relay never retried: {attempts} attempt(s)"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
