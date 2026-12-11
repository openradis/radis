//! Command-line / environment configuration.
//!
//! [`Cli`] is the raw parse; [`Config`] is what [`crate::start`] takes, and
//! is also what the test suite builds directly (no argv round trip).
//!
//! [`Cli`] → [`Config`] is fallible ([`TryFrom`], not `From`): three values
//! that flow straight from the command line into the relay used to be
//! validated only by their first real use — a `--relay-poll-ms 0` busy-polls
//! forever instead of failing to start, an unparseable
//! `--edge-invalidate-url` only shows up when the relay tries to dial it,
//! and an empty `--edge-token` (the CLI's own default) only shows up as a
//! `401` the relay retries forever, never as a reason the process refused to
//! start. This is a teaching example about doing exactly this kind of
//! validation at the boundary where untrusted/operator-supplied
//! configuration enters — see [`Config::try_from`] below.

use std::time::Duration;

use axum::http::{HeaderValue, Uri};
use clap::Parser;

use crate::relay::RelayConfig;

/// Floor on `--relay-poll-ms`. Below this, an idle outbox is polled often
/// enough to look like — and cost like — a busy loop rather than a
/// backstop; a committing mutation already wakes the relay directly (see
/// [`RelayConfig::poll_interval`](crate::relay::RelayConfig::poll_interval)),
/// so the poll interval only ever matters when nothing is happening.
pub const MIN_RELAY_POLL_MS: u64 = 10;

/// Raw command-line arguments.
#[derive(Parser, Clone)]
#[command(
    name = "fullstack-postgres",
    version,
    about = "RADIS durability slice: a Postgres-backed site whose cache invalidations \
commit with the data that requires them",
    long_about = "A server-rendered article site on Axum + SQLx + Postgres. Editing an \
article runs one transaction that updates the article and inserts the RADIS invalidation \
intent into radis_outbox; a relay task delivers that intent to a radis-edge out-of-band \
invalidation endpoint (delivery-profile §5) afterwards, at-least-once. If application \
state commits, the delivery intent commits with it."
)]
pub struct Cli {
    /// Postgres connection URL.
    #[arg(long, env = "DATABASE_URL")]
    pub database_url: String,

    /// Address to serve the application on.
    #[arg(long, env = "FULLSTACK_LISTEN", default_value = "127.0.0.1:3000")]
    pub listen: String,

    /// The consumer's out-of-band invalidation endpoint
    /// (delivery-profile §5.1).
    #[arg(
        long,
        env = "FULLSTACK_EDGE_INVALIDATE_URL",
        default_value = "http://127.0.0.1:8080/.well-known/radis/invalidate"
    )]
    pub edge_invalidate_url: String,

    /// Bearer credential the consumer has authorized (§5.4).
    #[arg(long, env = "FULLSTACK_EDGE_TOKEN", default_value = "")]
    pub edge_token: String,

    /// This application's own URI origin — scheme, host, and port if
    /// non-default (RFC 9110 §4.3.1) — sent as `RADIS-Invalidation-Origin`
    /// on every invalidation (delivery-profile §5.2.1).
    ///
    /// Configuration, not inference: the relay does not derive this from
    /// any request URL or from its own outbound connection, because
    /// neither one is reliably this application's origin once anything
    /// (a `radis-sync` fleet, a second reverse proxy) sits between the
    /// relay and the cache that actually stores the content. See
    /// `relay::RelayConfig::origin`'s docs.
    #[arg(long, env = "FULLSTACK_APP_ORIGIN", default_value = "")]
    pub app_origin: String,

    /// Postgres schema to pin every connection to. Unset means `public`.
    #[arg(long, env = "FULLSTACK_SCHEMA")]
    pub schema: Option<String>,

    /// How often the relay re-checks an empty outbox, in milliseconds. A
    /// committing mutation wakes it directly, so this is only a backstop.
    #[arg(long, default_value_t = 250)]
    pub relay_poll_ms: u64,

    /// Timeout for the complete invalidation request, in milliseconds.
    /// When targeting radis-sync, budget for every fan-out wave plus transport overhead.
    #[arg(
        long,
        env = "FULLSTACK_RELAY_REQUEST_TIMEOUT_MS",
        default_value_t = 5000
    )]
    pub relay_request_timeout_ms: u64,

    /// Do not run the relay in this process at all.
    ///
    /// The production shape: the web application and the relay are separate
    /// deployments reading one database. Nothing about the durability
    /// invariant changes, because the invariant is about the transaction,
    /// not about who delivers afterwards.
    #[arg(long)]
    pub no_relay: bool,

    /// Start the relay paused. Rows accumulate in `radis_outbox` until it is
    /// resumed.
    #[arg(long)]
    pub relay_paused: bool,

    /// Mount `GET /admin/relay` and `POST /admin/relay/{pause,resume}`.
    ///
    /// Off by default: this is a demonstration switch, and an unauthenticated
    /// one. The walkthrough and the tests turn it on explicitly.
    #[arg(long)]
    pub admin_control: bool,

    /// Do not insert seed articles into an empty database.
    #[arg(long)]
    pub no_seed: bool,
}

/// How the relay should start, if it runs here at all.
#[derive(Debug, Clone)]
pub struct RelayStartup {
    /// Where and how to deliver.
    pub config: RelayConfig,
    /// Whether it begins paused.
    pub start_paused: bool,
}

/// Validated configuration.
#[derive(Clone)]
pub struct Config {
    /// Postgres connection URL.
    pub database_url: String,
    /// Address to serve on.
    pub listen: String,
    /// Schema to pin connections to, if any.
    pub schema: Option<String>,
    /// Insert seed articles into an empty database.
    pub seed: bool,
    /// Mount the relay pause/resume routes.
    pub admin_control: bool,
    /// Relay settings, or `None` to run no relay in this process.
    pub relay: Option<RelayStartup>,
}

impl std::fmt::Debug for Cli {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cli")
            .field("database_url", &"[REDACTED]")
            .field("listen", &self.listen)
            .field("edge_invalidate_url", &self.edge_invalidate_url)
            .field("edge_token", &"[REDACTED]")
            .field("app_origin", &self.app_origin)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("database_url", &"[REDACTED]")
            .field("listen", &self.listen)
            .field("schema", &self.schema)
            .field("relay", &self.relay)
            .finish_non_exhaustive()
    }
}

impl TryFrom<Cli> for Config {
    type Error = String;

    /// Validate the flags that only matter when a relay actually runs in
    /// this process, and build [`Config`].
    ///
    /// Validation is skipped entirely under `--no-relay`: `edge_invalidate_url`,
    /// `edge_token`, and `relay_poll_ms` are then dead configuration this
    /// process will never read (the production shape puts the relay in a
    /// separate deployment — see [`Cli::no_relay`]'s docs), and rejecting a
    /// web-only process over a value it will never use would be a false
    /// positive, not a hardening.
    ///
    /// # Errors
    ///
    /// A specific, human-readable message if, and only if, the relay is
    /// enabled and: `relay_poll_ms` is below [`MIN_RELAY_POLL_MS`];
    /// `edge_invalidate_url` does not parse as an absolute `http`/`https`
    /// URL; or `edge_token` is empty, or cannot be used as an HTTP bearer
    /// credential (the same "visible ASCII, no control characters" rule
    /// `radis-sync`'s config loader applies to its own edge tokens).
    fn try_from(cli: Cli) -> Result<Self, String> {
        let relay = if cli.no_relay {
            None
        } else {
            if cli.relay_poll_ms < MIN_RELAY_POLL_MS {
                return Err(format!(
                    "--relay-poll-ms must be at least {MIN_RELAY_POLL_MS} (a lower value polls \
                     an idle outbox often enough to busy-poll instead of merely backstopping the \
                     wakeup a committing mutation already sends); got {}",
                    cli.relay_poll_ms
                ));
            }

            crate::relay::validate_invalidation_endpoint(&cli.edge_invalidate_url)
                .map_err(|e| e.to_string())?;

            if cli.edge_token.is_empty() {
                return Err(
                    "--edge-token must not be empty when the relay is running in this process \
                     (pass --no-relay if this process should not deliver invalidations)"
                        .to_owned(),
                );
            }
            // Proves the token can actually occur in an `Authorization:
            // Bearer <token>` header now, at startup, rather than as an
            // inexplicable per-delivery transport error later.
            HeaderValue::try_from(format!("Bearer {}", cli.edge_token)).map_err(|e| {
                format!(
                    "--edge-token cannot be used as an HTTP bearer credential (must be visible \
                     ASCII with no control characters): {e}"
                )
            })?;

            let origin = validate_app_origin(&cli.app_origin)?;

            let config = RelayConfig {
                invalidate_url: cli.edge_invalidate_url,
                token: cli.edge_token,
                origin,
                poll_interval: Duration::from_millis(cli.relay_poll_ms),
                request_timeout: Duration::from_millis(cli.relay_request_timeout_ms),
                ..RelayConfig::default()
            };
            config.validate().map_err(|e| e.to_string())?;
            Some(RelayStartup {
                config,
                start_paused: cli.relay_paused,
            })
        };

        Ok(Self {
            database_url: cli.database_url,
            listen: cli.listen,
            schema: cli.schema,
            seed: !cli.no_seed,
            admin_control: cli.admin_control,
            relay,
        })
    }
}

/// Validate and normalize `--app-origin` into the form
/// `RADIS-Invalidation-Origin` requires (delivery-profile §5.2.1): a
/// serializable URI origin, `scheme://host[:port]` and nothing else,
/// lowercase scheme and host, default port omitted.
///
/// Mirrors `edge/radis-edge/src/key.rs::parse_uri_origin` and its two
/// sibling copies in `radis-sync`/`radis-receipt` — reimplemented once more
/// here rather than shared, since this example has no dependency on any of
/// those crates and pulling one in for a dozen lines would defeat the
/// point of an example meant to be read standalone.
///
/// # Errors
///
/// A specific message if `raw` is empty, does not parse as a URL, has no
/// scheme or host, its scheme is not `http`/`https`, it embeds
/// username/password userinfo, or it carries a path (beyond an empty or
/// bare `/`), query, or fragment.
fn validate_app_origin(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err(
            "--app-origin must not be empty when the relay is running in this process: this \
             application's own URI origin is sent as RADIS-Invalidation-Origin on every \
             invalidation (delivery-profile §5.2.1), and there is no default to fall back to \
             (pass --no-relay if this process should not deliver invalidations)"
                .to_owned(),
        );
    }
    let uri: Uri = raw
        .parse()
        .map_err(|e| format!("--app-origin {raw:?} is not a valid URL: {e}"))?;
    let scheme = uri.scheme_str();
    if scheme != Some("http") && scheme != Some("https") {
        return Err(format!(
            "--app-origin {raw:?} must be an absolute http:// or https:// URL"
        ));
    }
    let Some(authority) = uri.authority() else {
        return Err(format!("--app-origin {raw:?} has no host"));
    };
    if authority.as_str().contains('@') {
        return Err(
            "--app-origin must not contain username/password userinfo — a URI origin is scheme, \
             host and port only"
                .to_owned(),
        );
    }
    match uri.path() {
        "" | "/" => {}
        _ => {
            return Err(format!(
                "--app-origin {raw:?} must not contain a path — a URI origin is scheme, host and \
                 port only"
            ));
        }
    }
    if uri.query().is_some() {
        return Err(format!(
            "--app-origin {raw:?} must not contain a query string — a URI origin is scheme, host \
             and port only"
        ));
    }

    let scheme = scheme.expect("checked above").to_ascii_lowercase();
    let host = authority.host().to_ascii_lowercase();
    let port = authority.port_u16();
    let default_port = matches!(
        (scheme.as_str(), port),
        ("http", Some(80)) | ("https", Some(443))
    );
    let mut normalized = format!("{scheme}://{host}");
    if !default_port && let Some(port) = authority.port() {
        normalized.push(':');
        normalized.push_str(port.as_str());
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: no Debug rendering of the configuration may
    /// print the edge bearer token or the database password.
    #[test]
    fn debug_never_prints_credentials() {
        const SENTINEL: &str = "synthetic-secret-sentinel-XYZ";
        let database_url = format!("postgres://radis:{SENTINEL}@127.0.0.1:5432/radis");
        let cli = parse(&[
            "app",
            "--database-url",
            &database_url,
            "--edge-token",
            SENTINEL,
            "--app-origin",
            "https://shop.example",
        ]);
        let cli_debug = format!("{cli:?}");
        let config = Config::try_from(cli).expect("valid config");
        let config_debug = format!("{config:?}");
        let relay_debug = format!("{:?}", config.relay.as_ref().expect("relay").config);
        // Positive control: the renderings still say what they are.
        assert!(relay_debug.contains("RelayConfig"), "{relay_debug}");
        for rendered in [&cli_debug, &config_debug, &relay_debug] {
            assert!(!rendered.contains(SENTINEL), "{rendered}");
        }
    }

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(args).expect("parses")
    }

    /// `--database-url` plus a valid `--edge-token` (the CLI's own default
    /// is empty, and empty is now a startup error — see `try_from`'s docs)
    /// followed by whatever `extra` flags the test needs, so a relay
    /// actually runs and its validation is exercised.
    fn parse_with_relay(extra: &[&str]) -> Cli {
        let mut args = vec![
            "app",
            "--database-url",
            "postgres:///x",
            "--edge-token",
            "demo-secret",
            "--app-origin",
            "https://shop.example",
        ];
        args.extend_from_slice(extra);
        parse(&args)
    }

    #[test]
    fn cli_request_timeout_reaches_the_relay_and_rejects_zero() {
        let configured: Config = parse_with_relay(&["--relay-request-timeout-ms", "45000"])
            .try_into()
            .expect("valid timeout");
        assert_eq!(
            configured.relay.unwrap().config.request_timeout,
            Duration::from_secs(45)
        );
        assert!(Config::try_from(parse_with_relay(&["--relay-request-timeout-ms", "0"])).is_err());
    }

    #[test]
    fn defaults_run_a_relay_that_is_not_paused() {
        let config: Config = parse_with_relay(&[]).try_into().expect("valid config");
        let relay = config.relay.expect("a relay by default");
        assert!(!relay.start_paused);
        assert!(config.seed);
        assert!(!config.admin_control);
    }

    #[test]
    fn no_relay_means_no_relay() {
        // No --edge-token, no --edge-invalidate-url override, no
        // --relay-poll-ms override: --no-relay means none of them are ever
        // read, so none of them are validated either.
        let config: Config = parse(&["app", "--database-url", "postgres:///x", "--no-relay"])
            .try_into()
            .expect("valid config");
        assert!(config.relay.is_none());
    }

    #[test]
    fn the_pause_switch_is_not_mounted_unless_asked_for() {
        let config: Config = parse_with_relay(&["--admin-control", "--relay-paused"])
            .try_into()
            .expect("valid config");
        assert!(config.admin_control);
        assert!(config.relay.expect("relay").start_paused);
    }

    #[test]
    fn relay_poll_ms_of_zero_is_a_specific_startup_error() {
        let cli = parse_with_relay(&["--relay-poll-ms", "0"]);
        let err = Config::try_from(cli).unwrap_err();
        assert!(err.contains("relay-poll-ms"), "{err}");
    }

    #[test]
    fn relay_poll_ms_below_the_floor_is_a_specific_startup_error() {
        let cli = parse_with_relay(&["--relay-poll-ms", "9"]);
        let err = Config::try_from(cli).unwrap_err();
        assert!(err.contains("relay-poll-ms"), "{err}");
        assert!(err.contains("10"), "{err}");
    }

    #[test]
    fn relay_poll_ms_at_the_floor_is_accepted() {
        let cli = parse_with_relay(&["--relay-poll-ms", "10"]);
        Config::try_from(cli).expect("10ms is exactly the documented floor");
    }

    #[test]
    fn relay_poll_ms_is_never_validated_under_no_relay() {
        let cli = parse(&[
            "app",
            "--database-url",
            "postgres:///x",
            "--no-relay",
            "--relay-poll-ms",
            "0",
        ]);
        Config::try_from(cli).expect("relay_poll_ms is dead configuration under --no-relay");
    }

    #[test]
    fn an_unparseable_edge_invalidate_url_is_a_specific_startup_error() {
        let cli = parse_with_relay(&["--edge-invalidate-url", "not a url at all"]);
        let err = Config::try_from(cli).unwrap_err();
        assert!(err.contains("edge-invalidate-url"), "{err}");
    }

    #[test]
    fn an_edge_invalidate_url_with_no_scheme_or_host_is_a_specific_startup_error() {
        let cli = parse_with_relay(&["--edge-invalidate-url", "not-a-url"]);
        let err = Config::try_from(cli).unwrap_err();
        assert!(err.contains("edge-invalidate-url"), "{err}");
    }

    #[test]
    fn a_non_http_edge_invalidate_url_scheme_is_a_specific_startup_error() {
        let cli = parse_with_relay(&["--edge-invalidate-url", "ftp://example.test/invalidate"]);
        let err = Config::try_from(cli).unwrap_err();
        assert!(err.contains("edge-invalidate-url"), "{err}");
        assert!(err.contains("http"), "{err}");
    }

    #[test]
    fn a_wrong_invalidation_resource_is_rejected_at_startup() {
        for url in [
            "https://example.test/unrelated-resource",
            "https://example.test/.well-known/radis/invalidate/",
            "https://example.test/.well-known/radis/invalidate?",
            "https://example.test/.well-known/radis/invalidate#other",
            "https://user:URL-PASSWORD-CANARY@example.test/.well-known/radis/invalidate",
        ] {
            let cli = parse_with_relay(&["--edge-invalidate-url", url]);
            let error = Config::try_from(cli).expect_err("invalid endpoint");
            assert!(error.contains("edge-invalidate-url"), "{error}");
            assert!(!error.contains("CANARY"), "{error}");
        }
    }

    #[test]
    fn an_empty_edge_token_is_a_specific_startup_error() {
        let cli = parse(&["app", "--database-url", "postgres:///x"]);
        let err = Config::try_from(cli).unwrap_err();
        assert!(err.contains("edge-token"), "{err}");
        assert!(err.contains("empty"), "{err}");
    }

    #[test]
    fn edge_token_is_never_validated_under_no_relay() {
        let cli = parse(&["app", "--database-url", "postgres:///x", "--no-relay"]);
        Config::try_from(cli).expect("edge_token is dead configuration under --no-relay");
    }

    #[test]
    fn an_edge_token_that_cannot_be_an_http_header_is_a_specific_startup_error() {
        let cli = parse(&[
            "app",
            "--database-url",
            "postgres:///x",
            "--edge-token",
            "secret\nsecond-line",
        ]);
        let err = Config::try_from(cli).unwrap_err();
        assert!(err.contains("edge-token"), "{err}");
        assert!(err.contains("bearer credential"), "{err}");
        assert!(
            !err.contains("second-line"),
            "the error must not expose the token"
        );
    }

    #[test]
    fn an_empty_app_origin_is_a_specific_startup_error() {
        let cli = parse(&[
            "app",
            "--database-url",
            "postgres:///x",
            "--edge-token",
            "demo-secret",
        ]);
        let err = Config::try_from(cli).unwrap_err();
        assert!(err.contains("app-origin"), "{err}");
        assert!(err.contains("empty"), "{err}");
    }

    #[test]
    fn app_origin_is_never_validated_under_no_relay() {
        let cli = parse(&["app", "--database-url", "postgres:///x", "--no-relay"]);
        Config::try_from(cli).expect("app_origin is dead configuration under --no-relay");
    }

    /// [`parse_with_relay`] always supplies `--app-origin`, so a test that
    /// wants a *different* value builds its own argument list rather than
    /// appending a second `--app-origin` — clap treats a single-valued flag
    /// given twice as a startup error in its own right, which would mask
    /// the validation error each of these tests actually pins.
    fn parse_with_relay_and_origin(origin: &str) -> Cli {
        parse(&[
            "app",
            "--database-url",
            "postgres:///x",
            "--edge-token",
            "demo-secret",
            "--app-origin",
            origin,
        ])
    }

    #[test]
    fn an_unparseable_app_origin_is_a_specific_startup_error() {
        let cli = parse_with_relay_and_origin("not a url at all");
        let err = Config::try_from(cli).unwrap_err();
        assert!(err.contains("app-origin"), "{err}");
    }

    #[test]
    fn an_app_origin_with_a_path_is_a_specific_startup_error() {
        let cli = parse_with_relay_and_origin("https://shop.example/x");
        let err = Config::try_from(cli).unwrap_err();
        assert!(err.contains("app-origin"), "{err}");
        assert!(err.contains("path"), "{err}");
    }

    #[test]
    fn an_app_origin_with_userinfo_is_a_specific_startup_error_without_exposing_it() {
        let cli = parse_with_relay_and_origin("https://user:URL-PASSWORD-CANARY@shop.example");
        let err = Config::try_from(cli).unwrap_err();
        assert!(err.contains("app-origin"), "{err}");
        assert!(err.contains("userinfo"), "{err}");
        assert!(
            !err.contains("CANARY"),
            "the error exposed URL userinfo: {err}"
        );
    }

    #[test]
    fn a_non_http_app_origin_scheme_is_a_specific_startup_error() {
        let cli = parse_with_relay_and_origin("ftp://shop.example");
        let err = Config::try_from(cli).unwrap_err();
        assert!(err.contains("app-origin"), "{err}");
        assert!(err.contains("http"), "{err}");
    }

    #[test]
    fn app_origin_is_normalized() {
        let cli = parse_with_relay_and_origin("HTTPS://Shop.Example:443");
        let config: Config = cli.try_into().expect("valid config");
        assert_eq!(
            config.relay.expect("relay").config.origin,
            "https://shop.example"
        );
    }
}
