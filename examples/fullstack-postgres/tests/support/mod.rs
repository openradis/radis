//! Shared harness for the Postgres-dependent tests.
//!
//! # Opting in
//!
//! Everything in `tests/atomicity.rs` and `tests/durability.rs` needs a real
//! Postgres. Those tests are **skipped, loudly, and pass** unless one of the
//! following is true, so that a plain `cargo test --workspace` on a machine
//! with no database stays green and fast:
//!
//! - `DATABASE_URL` is set — that URL is used; or
//! - `FULLSTACK_PG_TESTS=1` — [`DEFAULT_DATABASE_URL`] is used, which is what
//!   `docker-compose.yml` in this directory brings up.
//!
//! `tests/structure.rs` needs no database and always runs.
//!
//! # Isolation
//!
//! Each test gets its own Postgres **schema**, named after the test and
//! dropped-then-recreated at setup ([`TestDb::fresh`]). Two consequences
//! worth stating: tests can run in parallel without seeing each other's
//! outbox rows, and re-running the suite is deterministic because setup does
//! not depend on what a previous run left behind.

#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use fullstack_postgres::db;
use sqlx::PgPool;

/// The database `docker-compose.yml` in this directory serves.
pub const DEFAULT_DATABASE_URL: &str = "postgres://radis:radis@127.0.0.1:5432/radis";

/// The URL the Postgres tests should use, or `None` if they are not enabled.
///
/// Prints why it is skipping, so a green run is never silently a vacuous one.
pub fn database_url() -> Option<String> {
    if let Ok(url) = std::env::var("DATABASE_URL") {
        return Some(url);
    }
    if std::env::var("FULLSTACK_PG_TESTS").as_deref() == Ok("1") {
        return Some(DEFAULT_DATABASE_URL.to_owned());
    }
    eprintln!(
        "SKIPPING: this test needs Postgres. Enable it with either\n  \
         FULLSTACK_PG_TESTS=1 cargo test -p fullstack-postgres      (uses {DEFAULT_DATABASE_URL})\n\
         or\n  \
         DATABASE_URL=postgres://… cargo test -p fullstack-postgres\n\
         Start one with: docker compose -f examples/fullstack-postgres/docker-compose.yml up -d --wait"
    );
    None
}

/// A pool pinned to a schema of this test's own.
pub struct TestDb {
    /// The pool every query in the test should use.
    pub pool: PgPool,
    /// The schema name, for diagnostics.
    pub schema: String,
}

impl TestDb {
    /// Drop and recreate `t_<name>` without applying any migrations.
    ///
    /// This is only for migration-upgrade tests that must populate an older
    /// schema before applying the remaining migrations. Ordinary tests
    /// should use [`Self::fresh`].
    ///
    /// # Panics
    ///
    /// If the database is unreachable or the schema cannot be reset.
    pub async fn unmigrated(name: &str) -> Self {
        let url = std::env::var("DATABASE_URL")
            .ok()
            .or_else(|| {
                (std::env::var("FULLSTACK_PG_TESTS").as_deref() == Ok("1"))
                    .then(|| DEFAULT_DATABASE_URL.to_owned())
            })
            .expect("TestDb::unmigrated called without Postgres enabled");

        let schema = format!("t_{name}");
        assert!(
            schema
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
            "schema names are interpolated into SQL: {schema:?} is not [a-z0-9_]+"
        );

        // A connection with no `search_path` pinning, to reset the namespace.
        let admin = db::connect(&url, None).await.expect("connect to Postgres");
        for statement in [
            format!("DROP SCHEMA IF EXISTS {schema} CASCADE"),
            format!("CREATE SCHEMA {schema}"),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .execute(&admin)
                .await
                .expect("reset the test schema");
        }
        admin.close().await;

        let pool = db::connect(&url, Some(&schema))
            .await
            .expect("connect to the test schema");

        Self { pool, schema }
    }

    /// Drop and recreate `t_<name>`, migrate it, and hand back a pool pinned
    /// to it.
    ///
    /// # Panics
    ///
    /// If the database is unreachable or a migration will not apply — both of
    /// which are setup failures the test cannot meaningfully continue past.
    pub async fn fresh(name: &str) -> Self {
        let test_db = Self::unmigrated(name).await;
        db::migrate(&test_db.pool).await.expect("migrations apply");
        test_db
    }

    /// The URL a spawned [`fullstack_postgres::start`] should use.
    pub fn url() -> String {
        std::env::var("DATABASE_URL").unwrap_or_else(|_| DEFAULT_DATABASE_URL.to_owned())
    }

    /// Insert an article and return its id.
    pub async fn insert_article(&self, title: &str, body: &str) -> i64 {
        let (id,): (i64,) =
            sqlx::query_as("INSERT INTO articles (title, body) VALUES ($1, $2) RETURNING id")
                .bind(title)
                .bind(body)
                .fetch_one(&self.pool)
                .await
                .expect("insert an article");
        id
    }

    /// `(title, body)` as currently stored.
    pub async fn article(&self, id: i64) -> (String, String) {
        sqlx::query_as("SELECT title, body FROM articles WHERE id = $1")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .expect("read the article back")
    }

    /// Every outbox row, oldest first, as `(id, groups, delivered)`.
    pub async fn outbox(&self) -> Vec<(i64, Vec<String>, bool)> {
        sqlx::query_as(
            "SELECT id, groups, delivered_at IS NOT NULL \
             FROM radis_outbox ORDER BY created_at, id",
        )
        .fetch_all(&self.pool)
        .await
        .expect("read the outbox")
    }

    /// Wait until `id` is marked delivered, or fail with a diagnosis.
    ///
    /// # Panics
    ///
    /// If the deadline passes, reporting the row's `attempts` and
    /// `last_error` — which is the whole point of storing them.
    pub async fn await_delivered(&self, id: i64, within: Duration) {
        let deadline = Instant::now() + within;
        loop {
            let row: Option<(bool, i32, Option<String>)> = sqlx::query_as(
                "SELECT delivered_at IS NOT NULL, attempts, last_error \
                 FROM radis_outbox WHERE id = $1",
            )
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .expect("read the outbox row");

            match row {
                Some((true, _, _)) => return,
                Some((false, attempts, last_error)) => {
                    assert!(
                        Instant::now() < deadline,
                        "intent {id} was never delivered: {attempts} attempt(s), \
                         last error {last_error:?}"
                    );
                }
                None => panic!("there is no outbox row {id}"),
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Un-deliver a row, so the relay picks it up again. Used to make
    /// duplicate delivery happen on purpose.
    pub async fn clear_delivery(&self, id: i64) {
        sqlx::query("UPDATE radis_outbox SET delivered_at = NULL WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await
            .expect("clear delivered_at");
    }
}

/// Hand out a listen port for a child process.
///
/// Same reasoning as `tools/radis-check/tests/self_test.rs`: a released
/// ephemeral port can be handed to two tests at once, so candidates come from
/// a process-global counter and are bind-tested before use.
pub fn free_port() -> u16 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let base = 24_000u64 + u64::from(std::process::id() % 15_000);
    for _ in 0..2_000 {
        let candidate = (base + NEXT.fetch_add(1, Ordering::SeqCst)) % 40_000 + 20_000;
        let port = u16::try_from(candidate).expect("in range");
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no free port for a child process");
}

/// The bearer credential the child edge is started with.
pub const EDGE_TOKEN: &str = "fullstack-postgres-test-token";

/// A supervised `radis-edge`, shut down the way it is meant to be.
pub struct Edge {
    child: Child,
    /// The port it listens on.
    pub port: u16,
    /// `http://127.0.0.1:<port>`.
    pub base: String,
    stopped: bool,
}

impl Edge {
    /// Start a `radis-edge` on `port`, proxying to `origin`.
    ///
    /// `binary` is the path returned by [`edge_binary`] — resolve and check
    /// that first, the same way callers resolve `DATABASE_URL` via
    /// [`database_url`] before standing anything up, so a missing edge skips
    /// the test loudly instead of panicking here.
    pub fn spawn(binary: &std::path::Path, port: u16, origin: SocketAddr) -> Self {
        let mut command = Command::new(binary);
        command
            .arg("--listen")
            .arg(format!("127.0.0.1:{port}"))
            .arg("--origin")
            .arg(origin.to_string())
            .arg("--auth-token")
            .arg(EDGE_TOKEN)
            // §5.2.2: the allowlist is required whenever --auth-token is
            // set. Every article request in this suite addresses the edge
            // directly, with no Host override, so its own URI origin is
            // exactly `http://127.0.0.1:<port>` — the same value the
            // relay's `RelayConfig::origin` must be configured with (see
            // `RelayConfig::origin`'s docs and this suite's own
            // `--app-origin`/`RelayConfig` setup) for an out-of-band
            // invalidation to be authorized here at all.
            .arg("--invalidate-origin")
            .arg(format!("http://127.0.0.1:{port}"))
            .env(
                "RUST_LOG",
                std::env::var("RADIS_EDGE_TEST_LOG")
                    .as_deref()
                    .unwrap_or("error"),
            )
            .stdout(Stdio::null());
        if std::env::var("RADIS_EDGE_TEST_LOG").is_err() {
            command.stderr(Stdio::null());
        }
        let child = command.spawn().expect("failed to start radis-edge");
        Self {
            child,
            port,
            base: format!("http://127.0.0.1:{port}"),
            stopped: false,
        }
    }

    /// The out-of-band invalidation endpoint this edge exposes.
    pub fn invalidate_url(&self) -> String {
        format!("{}/.well-known/radis/invalidate", self.base)
    }

    /// Poll the edge's status endpoint until it answers.
    pub async fn wait_until_ready(&self, within: Duration) {
        let client = reqwest::Client::new();
        let url = format!("{}/.well-known/radis/status", self.base);
        let deadline = Instant::now() + within;
        loop {
            if let Ok(response) = client.get(&url).send().await
                && response.status().is_success()
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the child radis-edge on port {} never became ready",
                self.port
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// SIGINT, not SIGTERM and not SIGKILL: pingora treats SIGINT as its
    /// fast-shutdown signal, and a test that killed the process could not
    /// tell a clean exit from a hung one.
    ///
    /// # Panics
    ///
    /// If the signal cannot be sent, if the edge ignores it for `timeout`, or
    /// if the listen port is still held afterwards — an orphan edge would
    /// silently break the next test.
    pub async fn interrupt_and_wait(&mut self, timeout: Duration) {
        self.stopped = true;
        let pid = self.child.id().to_string();
        let sent = std::process::Command::new("kill")
            .args(["-INT", "--", &pid])
            .status()
            .expect("invoke kill(1) for the child edge");
        assert!(
            sent.success(),
            "could not signal the edge with SIGINT: kill(1) exited {sent}"
        );

        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait().expect("wait for the edge") {
                Some(_) => break,
                None => {
                    assert!(
                        Instant::now() < deadline,
                        "the edge ignored SIGINT for {timeout:?}"
                    );
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }
        }

        // No orphan: the listen port is bindable again, which it would not be
        // if a worker were still holding the socket.
        let deadline = Instant::now() + timeout;
        loop {
            if std::net::TcpListener::bind(("127.0.0.1", self.port)).is_ok() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "port {} is still held after the edge exited — an orphan is running",
                self.port
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

impl Drop for Edge {
    fn drop(&mut self) {
        if !self.stopped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Locate the reference edge, building it if necessary — or `None` if it is
/// not available.
///
/// - `RADIS_EDGE_BIN` — if set, that path is used directly (a prebuilt
///   binary, e.g. one produced by a released `radis-edge` in a repo that does
///   not carry the crate itself); or
/// - the existing workspace discovery: a `radis-edge` already built next to
///   this test binary is reused, and failing that, `cargo build -p
///   radis-edge` is tried in this workspace.
///
/// Same env var and prebuilt-binary approach as
/// `tools/radis-check/tests/self_test.rs`. Mirrors [`database_url`]: prints
/// why it is skipping and returns `None` rather than panicking, so a
/// workspace with no `radis-edge` crate at all (a split producer-only repo)
/// still leaves `cargo test --workspace` green — the edge-dependent tests
/// skip loudly instead of failing the build.
pub fn edge_binary() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("RADIS_EDGE_BIN") {
        return Some(PathBuf::from(path));
    }

    // `…/target/<profile>/deps/<test>-<hash>` → `…/target/<profile>`.
    let profile_dir = std::env::current_exe()
        .expect("test binary path")
        .parent()
        .and_then(|deps| deps.parent())
        .map(PathBuf::from)
        .expect("target/<profile>");
    let release = profile_dir.file_name().is_some_and(|n| n == "release");
    let prebuilt = profile_dir.join("radis-edge");
    if prebuilt.exists() {
        return Some(prebuilt);
    }

    let mut command = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    command
        .args([
            "build",
            "--locked",
            "-p",
            "radis-edge",
            "--bin",
            "radis-edge",
            "--message-format=json-render-diagnostics",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stderr(Stdio::inherit());
    if release {
        command.arg("--release");
    }
    // Cargo can place test executables in its build directory independently
    // of final binaries. Ask Cargo where it emitted this particular artifact.
    let built = command
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| {
            output
                .stdout
                .split(|byte| *byte == b'\n')
                .filter_map(|line| {
                    let msg: serde_json::Value = serde_json::from_slice(line).ok()?;
                    if msg["reason"] != "compiler-artifact" || msg["target"]["name"] != "radis-edge"
                    {
                        return None;
                    }
                    msg["executable"].as_str().map(PathBuf::from)
                })
                .find(|path| path.is_file())
        });

    built.or_else(|| {
        eprintln!(
            "SKIPPING: this test needs a radis-edge binary. Enable it with either\n  \
             RADIS_EDGE_BIN=/path/to/radis-edge cargo test -p fullstack-postgres\n\
             or, in a workspace that carries the radis-edge crate:\n  \
             cargo build -p radis-edge"
        );
        None
    })
}

/// `GET` through a client, returning `(status, cache-status, body)`.
pub async fn get(client: &reqwest::Client, url: &str) -> (u16, String, String) {
    let response = client.get(url).send().await.expect("GET succeeded");
    let status = response.status().as_u16();
    let cache_status = response
        .headers()
        .get("cache-status")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let body = response.text().await.expect("read the body");
    (status, cache_status, body)
}

/// A client that does not follow redirects, so a `303` is observable.
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .expect("build a client")
}
