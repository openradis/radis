//! The relay: the only thing in this example that talks to the edge.
//!
//! ```text
//!   SELECT oldest row WHERE delivered_at IS NULL
//!        │
//!        ▼
//!   radis_http::cache_group_invalidation_value(&groups)
//!        │
//!        ▼
//!   POST <edge>/.well-known/radis/invalidate      (delivery-profile §5)
//!     Authorization: Bearer <token>
//!     Cache-Group-Invalidation: "article:2", "articles:index"
//!     RADIS-Invalidation-Origin: "https://shop.example"     (config.origin)
//!        │
//!        ├── 204 ──▶ UPDATE radis_outbox SET delivered_at = now()   ← separate txn
//!        └── else ─▶ UPDATE attempts = attempts + 1, last_error = … ; back off
//! ```
//!
//! `RADIS-Invalidation-Origin` (spec §5.2.1) is `config.origin` —
//! **configuration, not inference.** This application is the one party in
//! the whole chain that actually knows its own URI origin with certainty;
//! guessing it from the request that happened to trigger a mutation, or
//! from whatever host the relay's own outbound connection uses, is exactly
//! the shape of mistake §5.2.1 exists to rule out (a relay, or any hop
//! between this app and the cache, is addressed at its *own* authority, not
//! this application's). See [`RelayConfig::origin`].
//!
//! It is a task inside this example, not a library: nothing here is meant to
//! be imported by another crate, and the workspace deliberately has no
//! `radis-outbox` crate for it to live in. See the README's "Extraction
//! review".
//!
//! # This is where the network lives
//!
//! The [`reqwest::Client`] is constructed here and never handed anywhere
//! else. [`crate::mutation`] and [`crate::outbox`] cannot reach it — not by
//! discipline, but because they are never given it and never import anything
//! that could build one.
//!
//! # At-least-once, on purpose
//!
//! `deliver_intent` returns after the edge has accepted the invalidation;
//! `delivered_at` is set afterwards, in its own transaction. A crash in that
//! gap replays the invalidation on the next start. That is the correct
//! trade: repeated invalidation is logically idempotent, but still costs
//! requests and can invalidate intervening refills. Recording delivery
//! before acknowledgment would instead risk losing pending intent while
//! the cache still serves content the origin has disavowed.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use radis_core::Group;
use reqwest::StatusCode;
use sqlx::PgPool;
use tokio::sync::Notify;

use crate::outbox::{self, PendingIntent};

/// Where and how the relay delivers.
#[derive(Clone)]
pub struct RelayConfig {
    /// Full URL of the consumer's out-of-band invalidation endpoint
    /// (delivery-profile §5.1), e.g.
    /// `http://127.0.0.1:8080/.well-known/radis/invalidate`.
    pub invalidate_url: String,
    /// Bearer credential the consumer has authorized (§5.4). There is no
    /// unauthenticated mode to fall back to.
    pub token: String,
    /// This application's own URI origin (scheme, host, normalized port —
    /// RFC 9110 §4.3.1), sent as `RADIS-Invalidation-Origin` (delivery
    /// profile §5.2.1) alongside every invalidation.
    ///
    /// **Configuration, not inference.** Earlier out-of-band invalidation
    /// designs scoped an event to the URI origin of the request that
    /// carried it — which breaks the moment anything sits between this
    /// relay and the cache that stores the content (a `radis-sync` fleet
    /// fan-out, say): that hop is addressed at *its own* authority, and an
    /// event scoped by "however this request happened to be routed" would
    /// silently name the wrong origin, or none at all. This application
    /// already knows its own origin — it is the one fact the origin
    /// admission process cannot get from the network, only from being told
    /// — so it is a configured value (`--app-origin` /
    /// `FULLSTACK_APP_ORIGIN`), never derived from a request URL, a `Host`
    /// header, or this relay's own outbound socket.
    pub origin: String,
    /// How long to wait before re-checking an empty outbox. Only a backstop:
    /// a committing mutation wakes the relay directly.
    pub poll_interval: Duration,
    /// First backoff step after a failed delivery.
    pub backoff_base: Duration,
    /// Ceiling on the (doubling) backoff.
    pub backoff_max: Duration,
    /// Per-request timeout for the POST to the edge.
    pub request_timeout: Duration,
}

impl std::fmt::Debug for RelayConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayConfig")
            .field("invalidate_url", &self.invalidate_url)
            .field("token", &"[REDACTED]")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            invalidate_url: "http://127.0.0.1:8080/.well-known/radis/invalidate".to_owned(),
            token: String::new(),
            origin: String::new(),
            poll_interval: Duration::from_millis(250),
            backoff_base: Duration::from_millis(100),
            backoff_max: Duration::from_secs(5),
            request_timeout: Duration::from_secs(5),
        }
    }
}

impl RelayConfig {
    /// Validate static delivery settings before selecting any outbox row.
    ///
    /// The command-line parser also checks these settings. This entry point
    /// protects callers that construct the example's config directly.
    /// Endpoint validation checks its address, not the remote implementation.
    ///
    /// # Errors
    ///
    /// A malformed origin or endpoint, or an empty/unrepresentable bearer
    /// credential, invalid timing bounds or an unrepresentable deadline.
    /// None of these errors identifies a defective outbox row.
    pub fn validate(&self) -> Result<(), DeliveryError> {
        let invalid = |message: &str| DeliveryError::InvalidConfiguration(message.to_owned());
        if self.poll_interval < Duration::from_millis(crate::config::MIN_RELAY_POLL_MS) {
            return Err(invalid("relay poll interval must be at least 10 ms"));
        }
        if self.backoff_base.is_zero()
            || self.backoff_max.is_zero()
            || self.backoff_base > self.backoff_max
        {
            return Err(invalid("relay backoff must satisfy 0 < base <= maximum"));
        }
        if self.request_timeout.is_zero() {
            return Err(invalid("relay request timeout must be positive"));
        }
        // Tokio deadlines must be representable even for programmatic callers.
        for duration in [
            self.poll_interval,
            self.backoff_base,
            self.backoff_max,
            self.request_timeout,
        ] {
            if std::time::Instant::now().checked_add(duration).is_none() {
                return Err(invalid(
                    "relay duration exceeds the platform's deadline range",
                ));
            }
        }
        origin_header_value(&self.origin)?;
        validate_invalidation_endpoint(&self.invalidate_url)?;
        if self.token.is_empty() || self.token.trim() != self.token {
            return Err(DeliveryError::InvalidConfiguration(
                "--edge-token must be nonempty without leading/trailing whitespace".to_owned(),
            ));
        }
        reqwest::header::HeaderValue::try_from(format!("Bearer {}", self.token)).map_err(|_| {
            DeliveryError::InvalidConfiguration(
                "--edge-token cannot be used as an HTTP bearer credential".to_owned(),
            )
        })?;
        Ok(())
    }
}

/// Reject wrong-resource acknowledgments before any request. Do not rewrite
/// the operator's URL or include possible URL credentials in diagnostics.
pub(crate) fn validate_invalidation_endpoint(raw: &str) -> Result<(), DeliveryError> {
    let invalid = |message: &str| DeliveryError::InvalidConfiguration(message.to_owned());
    let url = reqwest::Url::parse(raw)
        .map_err(|_| invalid("--edge-invalidate-url is not a valid absolute URL"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(invalid(
            "--edge-invalidate-url must be an absolute http:// or https:// URL",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid(
            "--edge-invalidate-url must not contain username/password userinfo",
        ));
    }
    if url.path() != "/.well-known/radis/invalidate"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid(
            "--edge-invalidate-url must use /.well-known/radis/invalidate without a query or fragment",
        ));
    }
    Ok(())
}

/// The relay's run/pause switch, and its doorbell.
///
/// Pausing exists so the walkthrough and the tests can make "the process
/// that delivers invalidations is not running right now" a real, observable
/// state rather than a story. It is not a production feature; see
/// [`crate::config`] for why the endpoint that drives it is off by default.
#[derive(Debug)]
pub struct RelayControl {
    enabled: AtomicBool,
    wake: Notify,
}

impl RelayControl {
    /// A control starting in the given state.
    #[must_use]
    pub fn new(enabled: bool) -> Arc<Self> {
        Arc::new(Self {
            enabled: AtomicBool::new(enabled),
            wake: Notify::new(),
        })
    }

    /// Stop delivering. Rows keep accumulating in `radis_outbox`.
    pub fn pause(&self) {
        self.enabled.store(false, Ordering::SeqCst);
        self.wake.notify_waiters();
    }

    /// Start delivering again, immediately.
    pub fn resume(&self) {
        self.enabled.store(true, Ordering::SeqCst);
        self.wake.notify_waiters();
    }

    /// Whether the relay is currently delivering.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    /// Nudge the relay: something was just committed.
    ///
    /// Purely an optimization. The poll interval would find the row anyway;
    /// correctness never depends on this call happening, which is why the
    /// mutation path can ignore a failure to make it.
    pub fn wake(&self) {
        self.wake.notify_waiters();
    }

    async fn wait(&self, at_most: Duration) {
        let _ = tokio::time::timeout(at_most, self.wake.notified()).await;
    }
}

/// Why one delivery attempt did not succeed.
#[derive(Debug)]
pub enum DeliveryError {
    /// A stored group name is not a well-formed [`Group`]. Retrying will not
    /// help, so the relay quarantines the row visibly instead of blocking
    /// later valid intentions behind it.
    Malformed(String),
    /// The intent had no groups at all — nothing to put in the header.
    Empty,
    /// `config.origin` is not a well-formed URI origin. This is a static
    /// configuration error; it must never quarantine a stored intention.
    MalformedOrigin(String),
    /// A static delivery setting is invalid, independently of every row.
    InvalidConfiguration(String),
    /// The request never completed (connection refused, timeout, DNS).
    Transport(String),
    /// The edge answered, but not with `204 No Content`. `401` means the
    /// credential is wrong; `403` means either that, or (§5.2.2) that
    /// `--app-origin` names an origin the edge's own configured allowlist
    /// does not authorize this credential for; `400` means one of the two
    /// headers this relay built was rejected, which would be a bug in this
    /// relay or a mismatch between `--app-origin` and how the edge is
    /// configured.
    Rejected {
        /// The status the edge returned.
        status: u16,
    },
}

impl std::fmt::Display for DeliveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(name) => write!(f, "stored group name is not well-formed: {name:?}"),
            Self::Empty => write!(f, "outbox row names no groups"),
            Self::MalformedOrigin(origin) => {
                write!(f, "configured --app-origin is not well-formed: {origin:?}")
            }
            Self::InvalidConfiguration(message) => write!(f, "{message}"),
            Self::Transport(e) => write!(f, "could not reach the invalidation endpoint: {e}"),
            Self::Rejected { status } => {
                write!(f, "the invalidation endpoint answered {status}, not 204")
            }
        }
    }
}

impl std::error::Error for DeliveryError {}

impl DeliveryError {
    /// Whether this row can **never** be delivered, no matter how many times
    /// it is retried — as opposed to a delivery failure that a retry might
    /// still resolve.
    ///
    /// Only [`Malformed`](Self::Malformed) and [`Empty`](Self::Empty)
    /// qualify: these are defects in the stored row itself. Static
    /// configuration errors such as [`MalformedOrigin`](Self::MalformedOrigin)
    /// must be corrected by the operator, and cannot make a valid row poison.
    /// [`Transport`](Self::Transport) and [`Rejected`](Self::Rejected) are
    /// facts about *this attempt* reaching the edge — the edge could be back
    /// up, or the credential could be fixed, by the next attempt — so those
    /// keep retrying forever, which is the durability law this relay exists
    /// to uphold (see the README's "At-least-once, and what a duplicate
    /// costs"). This distinction is what [`crate::outbox::quarantine`] is
    /// for and [`crate::outbox::record_failure`] is not: see the internal
    /// pre-launch audit's EXAMPLE-02 finding — retrying the oldest malformed
    /// row forever used to block every row behind it.
    #[must_use]
    pub fn is_locally_invalid(&self) -> bool {
        matches!(self, Self::Malformed(_) | Self::Empty)
    }
}

/// Turn stored group names into the `Cache-Group-Invalidation` field value.
///
/// This goes through [`radis_http::cache_group_invalidation_value`] — the
/// same codec the conformance vectors test and the edge parses with — rather
/// than joining strings here. A producer that hand-rolled the RFC 9651
/// `sf-string` list would be a second, private dialect of the profile, which
/// is exactly what this project refuses to have.
///
/// # Errors
///
/// [`DeliveryError::Malformed`] if a stored name is not a valid
/// [`Group`], [`DeliveryError::Empty`] if there are none.
pub fn invalidation_header_value(groups: &[String]) -> Result<String, DeliveryError> {
    let parsed: Result<Vec<Group>, DeliveryError> = groups
        .iter()
        .map(|name| Group::new(name.clone()).map_err(|_| DeliveryError::Malformed(name.clone())))
        .collect();
    radis_http::cache_group_invalidation_value(&parsed?).ok_or(DeliveryError::Empty)
}

/// Wrap `origin` as the `RADIS-Invalidation-Origin` field value (delivery
/// profile §5.2.1): a single RFC 9651 `sf-string`.
///
/// Goes through the dedicated URI-origin field codec rather than treating
/// an origin as a cache group or hand-quoting it.
///
/// # Errors
///
/// [`DeliveryError::MalformedOrigin`] if `origin` is not a URI origin (in
/// practice unreachable because configuration validates it at startup).
fn origin_header_value(origin: &str) -> Result<String, DeliveryError> {
    let origin = radis_http::UriOrigin::parse(origin)
        .map_err(|_| DeliveryError::MalformedOrigin(origin.to_owned()))?;
    Ok(radis_http::invalidation_origin_value(&origin))
}

/// Deliver one invalidation to the edge, and return only once it has been
/// accepted.
///
/// # Errors
///
/// Any [`DeliveryError`]. The caller decides whether to retry; this function
/// has no opinion and no state.
///
/// Internal to the example: only the relay's no-redirect client may make
/// acceptance decisions. Embedding goes through `start` or `run`.
pub(crate) async fn deliver_intent(
    client: &reqwest::Client,
    config: &RelayConfig,
    groups: &[String],
) -> Result<StatusCode, DeliveryError> {
    config.validate()?;
    let value = invalidation_header_value(groups)?;
    let origin_value = origin_header_value(&config.origin)?;

    let response = client
        .post(&config.invalidate_url)
        .header("cache-group-invalidation", value)
        .header("radis-invalidation-origin", origin_value)
        .bearer_auth(&config.token)
        .timeout(config.request_timeout)
        .send()
        .await
        .map_err(|e| DeliveryError::Transport(e.to_string()))?;

    let status = response.status();
    if status == StatusCode::NO_CONTENT {
        Ok(status)
    } else {
        Err(DeliveryError::Rejected {
            status: status.as_u16(),
        })
    }
}

/// Build the one [`reqwest::Client`] this relay's `run` loop uses.
///
/// Delivery-profile §5.3.1 attaches acceptance to exactly `204` from the
/// edge this relay addressed — never to whatever a followed redirect
/// eventually answers. `reqwest`'s default policy follows up to 10
/// redirects transparently, which would let a `302`/`303` from a misrouted
/// or compromised edge produce an observed `204` that did not come from
/// `config.invalidate_url` at all, and `deliver_intent` would mark the
/// row delivered on the strength of it. Disabling redirects means a `3xx`
/// reaches `deliver_intent` as itself — not exactly `204` — which its
/// existing status check already turns into [`DeliveryError::Rejected`], a
/// retryable failure, never a delivered row. Mirrors
/// `tools/radis-check/src/client.rs`'s identical refusal to let a client
/// library's convenience behavior sit between a conformance decision and
/// the bytes that were actually sent.
///
/// Split out from [`run`] so a test can build exactly the client
/// production uses, rather than a bare [`reqwest::Client::new()`] that
/// would not exercise this policy at all.
fn build_client(request_timeout: Duration) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(request_timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

/// Run the relay until the task is dropped or aborted.
///
/// One row at a time, oldest first, forever. Cancelling this future at any
/// point is safe in the only sense that matters: it can lose a
/// `delivered_at` update, never a delivery intent.
pub fn run(
    pool: PgPool,
    config: RelayConfig,
    control: Arc<RelayControl>,
) -> Result<impl std::future::Future<Output = ()> + Send, String> {
    config.validate().map_err(|error| error.to_string())?;
    let client = build_client(config.request_timeout).map_err(|error| {
        format!(
            "relay: could not build an HTTP client: {}",
            error.without_url()
        )
    })?;
    Ok(async move {
        let mut backoff = config.backoff_base;

        loop {
            if !control.is_running() {
                control.wait(config.poll_interval).await;
                continue;
            }

            match outbox::next_pending(&pool).await {
                Ok(None) => {
                    backoff = config.backoff_base;
                    control.wait(config.poll_interval).await;
                }
                Ok(Some(intent)) => match deliver_one(&pool, &client, &config, &intent).await {
                    // A quarantined row is resolved, not merely deferred: reset
                    // backoff so the next (deliverable) row is tried immediately
                    // rather than waiting out a delay that was meant for
                    // transient delivery failures.
                    Outcome::Delivered | Outcome::Quarantined => {
                        backoff = config.backoff_base;
                    }
                    Outcome::Failed => {
                        tokio::time::sleep(backoff).await;
                        backoff = backoff.saturating_mul(2).min(config.backoff_max);
                    }
                },
                Err(e) => {
                    eprintln!("relay: could not read the outbox: {e}");
                    tokio::time::sleep(backoff).await;
                    backoff = backoff.saturating_mul(2).min(config.backoff_max);
                }
            }
        }
    })
}

/// What happened to one row after one delivery attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// The edge accepted it and `delivered_at` is set.
    Delivered,
    /// It is locally invalid and will never be deliverable; it has been
    /// removed from [`outbox::next_pending`]'s view permanently.
    Quarantined,
    /// A transient delivery failure. The row stays pending and untouched
    /// otherwise; the caller backs off and will see it again.
    Failed,
}

/// One attempt at one row.
async fn deliver_one(
    pool: &PgPool,
    client: &reqwest::Client,
    config: &RelayConfig,
    intent: &PendingIntent,
) -> Outcome {
    match deliver_intent(client, config, &intent.groups).await {
        Ok(status) => {
            // ── the at-least-once window opens here ────────────────────
            // The edge has accepted the invalidation. If this process dies
            // now, the row is still pending and the next start delivers it
            // again. It is logically idempotent, but incurs another request
            // and may invalidate content refilled between attempts.
            if let Err(e) = outbox::mark_delivered(pool, intent.id).await {
                eprintln!(
                    "relay: intent {} was accepted ({}) but could not be marked delivered: {e} \
                     — intent remains pending; retry can invalidate intervening refills",
                    intent.id, status
                );
                return Outcome::Failed;
            }
            // ── and closes here ────────────────────────────────────────
            Outcome::Delivered
        }
        Err(e) if e.is_locally_invalid() => {
            // Not a delivery failure: no network was involved, and retrying
            // will produce the exact same answer every time. Quarantine it
            // — loudly, since a permanently-undeliverable row is an operator
            // problem, not something to retry silently forever (which is
            // exactly what used to block every row behind it).
            let message = e.to_string();
            eprintln!(
                "relay: QUARANTINED intent {} — locally invalid and will never be \
                 deliverable: {message}. See the README's \"Dead-letter visibility\".",
                intent.id
            );
            if let Err(e) = outbox::quarantine(pool, intent.id, &message).await {
                eprintln!(
                    "relay: could not quarantine intent {}: {e} — it remains pending \
                     and will be retried, which will fail the same way",
                    intent.id
                );
                return Outcome::Failed;
            }
            Outcome::Quarantined
        }
        Err(e) => {
            let message = e.to_string();
            eprintln!(
                "relay: intent {} not delivered (attempt {}): {message}",
                intent.id,
                intent.attempts + 1
            );
            if let Err(e) = outbox::record_failure(pool, intent.id, &message).await {
                eprintln!(
                    "relay: could not record the failure for intent {}: {e}",
                    intent.id
                );
            }
            Outcome::Failed
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn programmatic_timing_validation_prevents_hot_loops_and_invalid_deadlines() {
        let valid = RelayConfig {
            origin: "https://shop.example".into(),
            token: "test".into(),
            poll_interval: Duration::from_millis(10),
            ..RelayConfig::default()
        };
        assert!(valid.validate().is_ok());
        let cases = [
            RelayConfig {
                poll_interval: Duration::ZERO,
                ..valid.clone()
            },
            RelayConfig {
                poll_interval: Duration::from_millis(9),
                ..valid.clone()
            },
            RelayConfig {
                backoff_base: Duration::ZERO,
                ..valid.clone()
            },
            RelayConfig {
                backoff_max: Duration::ZERO,
                ..valid.clone()
            },
            RelayConfig {
                backoff_base: Duration::from_secs(6),
                ..valid.clone()
            },
            RelayConfig {
                request_timeout: Duration::ZERO,
                ..valid.clone()
            },
            RelayConfig {
                request_timeout: Duration::MAX,
                ..valid.clone()
            },
        ];
        for config in cases {
            assert!(matches!(
                config.validate(),
                Err(DeliveryError::InvalidConfiguration(_))
            ));
        }
        assert!(
            RelayConfig {
                backoff_base: valid.backoff_max,
                ..valid
            }
            .validate()
            .is_ok()
        );
    }

    async fn deliver_to_status(status: StatusCode) -> Result<StatusCode, DeliveryError> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake invalidation endpoint");
        let addr = listener.local_addr().expect("read fake endpoint address");
        let app = axum::Router::new().route(
            "/.well-known/radis/invalidate",
            axum::routing::post(move || async move { status }),
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve fake invalidation endpoint");
        });
        let config = RelayConfig {
            invalidate_url: format!("http://{addr}/.well-known/radis/invalidate"),
            token: "test-token".to_owned(),
            origin: "https://shop.example".to_owned(),
            ..RelayConfig::default()
        };

        let result =
            deliver_intent(&reqwest::Client::new(), &config, &["article:2".to_owned()]).await;
        server.abort();
        let _ = server.await;
        result
    }

    #[test]
    fn header_value_goes_through_the_codec() {
        let value =
            invalidation_header_value(&["article:2".to_owned(), "articles:index".to_owned()])
                .expect("well-formed");
        assert_eq!(value, "\"article:2\", \"articles:index\"");
    }

    #[test]
    fn no_groups_is_an_error_not_an_empty_header() {
        // An empty `Cache-Group-Invalidation` is not a valid sf-list, and
        // sending one would be a malformed request the edge must answer 400.
        assert!(matches!(
            invalidation_header_value(&[]),
            Err(DeliveryError::Empty)
        ));
    }

    #[test]
    fn a_group_name_that_will_not_parse_is_reported_not_smuggled() {
        let bad = "\u{7f}not printable".to_owned();
        assert!(matches!(
            invalidation_header_value(&[bad]),
            Err(DeliveryError::Malformed(_))
        ));
    }

    #[test]
    fn origin_header_value_goes_through_the_codec() {
        let value = origin_header_value("https://shop.example").expect("well-formed");
        assert_eq!(value, "\"https://shop.example\"");
    }

    #[test]
    fn an_origin_that_will_not_parse_is_reported_not_smuggled() {
        let bad = "\u{7f}not printable";
        assert!(matches!(
            origin_header_value(bad),
            Err(DeliveryError::MalformedOrigin(_))
        ));
    }

    #[test]
    fn static_configuration_errors_never_identify_poison_rows() {
        for error in [
            DeliveryError::MalformedOrigin("https://shop.example/path".to_owned()),
            DeliveryError::InvalidConfiguration("wrong endpoint".to_owned()),
        ] {
            assert!(!error.is_locally_invalid());
        }
        assert!(DeliveryError::Empty.is_locally_invalid());
        assert!(DeliveryError::Malformed("\u{7f}".to_owned()).is_locally_invalid());
    }

    #[tokio::test]
    async fn invalid_configuration_stops_before_accessing_the_outbox() {
        // A closed lazy pool cannot perform a query. If run entered its
        // normal select/retry loop, it would never finish on its own.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused")
            .unwrap();
        pool.close().await;
        let config = RelayConfig {
            token: "test-token".to_owned(),
            origin: "https://shop.example/has-a-path".to_owned(),
            ..RelayConfig::default()
        };
        assert!(run(pool, config, RelayControl::new(true)).is_err());
    }

    #[test]
    fn direct_relay_configuration_rejects_wrong_endpoints() {
        for url in [
            "https://edge.example/ordinary-resource",
            "https://edge.example/.well-known/radis/invalidate?scope=other",
            "https://edge.example/.well-known/radis/invalidate#other",
            "https://user:URL-PASSWORD-CANARY@edge.example/.well-known/radis/invalidate",
        ] {
            let config = RelayConfig {
                invalidate_url: url.to_owned(),
                token: "test-token".to_owned(),
                origin: "https://shop.example".to_owned(),
                ..RelayConfig::default()
            };
            let error = config.validate().expect_err("invalid endpoint");
            assert!(!error.is_locally_invalid());
            assert!(!error.to_string().contains("CANARY"));
        }
    }

    #[tokio::test]
    async fn pause_and_resume_are_observable() {
        let control = RelayControl::new(true);
        assert!(control.is_running());
        control.pause();
        assert!(!control.is_running());
        control.resume();
        assert!(control.is_running());
    }

    #[tokio::test]
    async fn only_204_means_the_edge_accepted_the_invalidation() {
        assert_eq!(
            deliver_to_status(StatusCode::NO_CONTENT)
                .await
                .expect("204 is the profile's success response"),
            StatusCode::NO_CONTENT
        );

        for status in [StatusCode::OK, StatusCode::ACCEPTED] {
            assert!(matches!(
                deliver_to_status(status).await,
                Err(DeliveryError::Rejected { status: actual })
                    if actual == status.as_u16()
            ));
        }
    }

    /// Spec §5.3.1 attaches acceptance to exactly `204` from the edge this
    /// relay addressed. Before this test's fix, `run`'s client followed
    /// redirects by default, so a misrouted or compromised edge answering
    /// `302`/`303` toward a second endpoint that itself answers `204`
    /// would be reported as `Ok(NO_CONTENT)` — a row marked delivered on
    /// the strength of a `204` this relay never actually got from
    /// `config.invalidate_url`. This drives `deliver_intent` through
    /// [`build_client`], the exact client `run` constructs in production,
    /// rather than a bare `reqwest::Client::new()` that would not exercise
    /// the fix at all.
    #[tokio::test]
    async fn a_redirect_from_the_edge_is_rejected_and_the_redirect_target_is_never_contacted() {
        for redirect_status in [
            StatusCode::MOVED_PERMANENTLY,
            StatusCode::FOUND,
            StatusCode::SEE_OTHER,
            StatusCode::TEMPORARY_REDIRECT,
            StatusCode::PERMANENT_REDIRECT,
        ] {
            // The decoy answers `204` to *any* method: a followed
            // Some redirect codes rewrite POST to GET and some preserve it,
            // so a `POST`-only decoy would still answer non-204 to a
            // followed redirect and this test would pass for the wrong
            // reason — proving nothing about whether the redirect was
            // actually followed. Answering `204` unconditionally means
            // the only thing standing between "an unrelated endpoint's
            // 204" and "this row gets marked delivered" is whether the
            // client follows the redirect at all.
            let decoy_hits = Arc::new(AtomicUsize::new(0));
            let decoy_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind decoy endpoint");
            let decoy_addr = decoy_listener.local_addr().expect("decoy endpoint address");
            let decoy_hits_for_route = Arc::clone(&decoy_hits);
            let decoy_app = axum::Router::new().route(
                "/.well-known/radis/invalidate",
                axum::routing::any(move || {
                    let hits = Arc::clone(&decoy_hits_for_route);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        StatusCode::NO_CONTENT
                    }
                }),
            );
            let decoy_server = tokio::spawn(async move {
                axum::serve(decoy_listener, decoy_app)
                    .await
                    .expect("serve decoy endpoint");
            });
            let decoy_url = format!("http://{decoy_addr}/.well-known/radis/invalidate");

            let redirecting_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind redirecting endpoint");
            let redirecting_addr = redirecting_listener
                .local_addr()
                .expect("redirecting endpoint address");
            let redirecting_app = axum::Router::new().route(
                "/.well-known/radis/invalidate",
                axum::routing::post(move || {
                    let decoy_url = decoy_url.clone();
                    async move {
                        use axum::response::IntoResponse;
                        let mut response = redirect_status.into_response();
                        response.headers_mut().insert(
                            axum::http::header::LOCATION,
                            axum::http::HeaderValue::try_from(decoy_url)
                                .expect("valid Location header value"),
                        );
                        response
                    }
                }),
            );
            let redirecting_server = tokio::spawn(async move {
                axum::serve(redirecting_listener, redirecting_app)
                    .await
                    .expect("serve redirecting endpoint");
            });

            let config = RelayConfig {
                invalidate_url: format!("http://{redirecting_addr}/.well-known/radis/invalidate"),
                token: "test-token".to_owned(),
                origin: "https://shop.example".to_owned(),
                ..RelayConfig::default()
            };
            let client = build_client(config.request_timeout)
                .expect("a default reqwest client can be constructed");

            let result = deliver_intent(&client, &config, &["article:2".to_owned()]).await;

            redirecting_server.abort();
            let _ = redirecting_server.await;
            decoy_server.abort();
            let _ = decoy_server.await;

            assert!(
                matches!(
                    result,
                    Err(DeliveryError::Rejected { status })
                        if status == redirect_status.as_u16()
                ),
                "a {redirect_status} must be a rejected delivery, not acceptance: {result:?}"
            );
            assert_eq!(
                decoy_hits.load(Ordering::SeqCst),
                0,
                "the redirect target must never be contacted — following it is exactly the \
                 bug this test pins"
            );
        }
    }
}
