//! The HTTP surface: three pages, one mutation, and an optional switch.
//!
//! | Route | Delivery declaration |
//! | --- | --- |
//! | `GET /` | `public`, shared 60s, group `articles:index` |
//! | `GET /article/{id}` | `public`, browser 15s / shared 60s, group `article:{id}` |
//! | `GET /article/{id}/edit` | `no_store` (a form is not a representation to cache) |
//! | `POST /article/{id}/edit` | `no_store`, and **no** `Cache-Group-Invalidation` |
//! | `GET /healthz` | `no_store` (readiness, for the walkthrough and tests) |
//!
//! # Why the POST does not piggyback
//!
//! `axum-site`, the other example, answers its edit with
//! `Cache-Group-Invalidation` — RFC 9875's piggyback binding, which works
//! because that request traversed the cache. This example deliberately does
//! not, and the omission is the point: a piggybacked invalidation is only
//! delivered if the mutation happened to go through the edge, and if the
//! response happened to reach it. Neither is a property an application can
//! promise about an admin tool, a cron job, or a webhook. The intent goes to
//! the outbox instead, where it is durable, and out-of-band delivery
//! (delivery-profile §5) takes it from there whenever the edge is reachable.
//!
//! Emitting both would also be defensible in production — belt and braces —
//! but it would make this demonstration dishonest: you could not tell which
//! mechanism made the cache correct.

use std::sync::Arc;

use askama::Template;
use axum::Router;
use axum::extract::{Form, Path, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use radis_core::{CachePolicy, seconds};
use radis_tower::{Delivery, RadisLayer};
use serde::Deserialize;
use sqlx::PgPool;

use crate::db::{self, Article, ArticleSummary};
use crate::groups::{ArticleId, ArticleIndex};
use crate::mutation::{self, ArticleEdit};
use crate::relay::RelayControl;

/// Everything a handler needs.
#[derive(Clone)]
pub struct AppState {
    /// The connection pool.
    pub pool: PgPool,
    /// The relay's run/pause switch — read and written only by the admin
    /// routes, and nudged by the mutation handler after it commits.
    pub relay: Arc<RelayControl>,
}

#[derive(Template)]
#[template(path = "index.html")]
struct IndexPage {
    articles: Vec<ArticleSummary>,
}

#[derive(Template)]
#[template(path = "article.html")]
struct ArticlePage {
    article: Article,
}

#[derive(Template)]
#[template(path = "edit.html")]
struct EditPage {
    article: Article,
}

/// The form `POST /article/{id}/edit` accepts.
#[derive(Debug, Deserialize)]
pub struct EditForm {
    /// New title.
    pub title: String,
    /// New body.
    pub body: String,
}

/// Anything that stops a handler. Always `no_store`: an error page is never
/// a representation worth caching, and caching one would outlive the fault.
struct AppError(StatusCode, String);

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        (
            self.0,
            Delivery::new(Html(format!("<h1>{}</h1><p>{}</p>", self.0, self.1)))
                .cache(CachePolicy::no_store()),
        )
            .into_response()
    }
}

impl From<sqlx::Error> for AppError {
    fn from(e: sqlx::Error) -> Self {
        // A raw `sqlx::Error` can echo back query text, column/table names,
        // or connection details — useful to whoever is reading this
        // process's own logs, not to whoever is looking at the response in
        // a browser. This example teaches the durability invariant, not
        // error handling, but "log the real error, return a generic one"
        // is the pattern worth modeling even here (FULLSTACK-OPS): the full
        // error goes to stderr; the response gets a fixed, uninformative
        // message and nothing else.
        eprintln!("fullstack-postgres: database error: {e}");
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal error".to_owned(),
        )
    }
}

impl From<askama::Error> for AppError {
    fn from(e: askama::Error) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, format!("render: {e}"))
    }
}

fn not_found(what: &str) -> AppError {
    AppError(StatusCode::NOT_FOUND, format!("no such {what}"))
}

/// `GET /` — the index, from Postgres, cacheable in the shared cache only.
async fn index(State(state): State<AppState>) -> Result<Response, AppError> {
    let articles = db::list_articles(&state.pool).await?;
    let body = Html(IndexPage { articles }.render()?);

    // Browsers always revalidate (no `browser_ttl`); the edge may hold it for
    // a minute. One declaration, two audiences.
    Ok(Delivery::new(body)
        .cache(CachePolicy::public().shared_ttl(seconds(60)))
        .group(ArticleIndex)
        .into_response())
}

/// `GET /article/{id}` — one article, depending only on its own data.
async fn article(State(state): State<AppState>, Path(id): Path<i64>) -> Result<Response, AppError> {
    let article = db::get_article(&state.pool, id)
        .await?
        .ok_or_else(|| not_found("article"))?;
    let body = Html(ArticlePage { article }.render()?);

    // This template renders only this article. Linking to the index does
    // not make its bytes depend on every article listed there.
    Ok(Delivery::new(body)
        .cache(
            CachePolicy::public()
                .browser_ttl(seconds(15))
                .shared_ttl(seconds(60)),
        )
        .group(ArticleId(id))
        .into_response())
}

/// `GET /article/{id}/edit` — a plain form. Never cached.
async fn edit_form(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let article = db::get_article(&state.pool, id)
        .await?
        .ok_or_else(|| not_found("article"))?;
    let body = Html(EditPage { article }.render()?);
    Ok(Delivery::new(body)
        .cache(CachePolicy::no_store())
        .into_response())
}

/// `POST /article/{id}/edit` — the durability invariant, as one handler.
///
/// One transaction updates the article and records the invalidation intent;
/// the commit makes both durable together. Only after that does this handler
/// return — and even then it has not talked to the edge, because talking to
/// the edge is not its job.
async fn edit_submit(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Form(form): Form<EditForm>,
) -> Result<Response, AppError> {
    let edit = ArticleEdit {
        title: form.title,
        body: form.body,
    };

    let mut tx = state.pool.begin().await?;
    let staged = mutation::edit_article(&mut tx, id, &edit).await?;
    let Some(staged) = staged else {
        tx.rollback().await?;
        return Err(not_found("article"));
    };
    // Both writes, or neither. Nothing has been sent anywhere yet, and the
    // transaction has been open for exactly two statements' worth of time.
    tx.commit().await?;

    // Committed: the intent is recorded with the edit. Wake the relay to
    // attempt delivery; pending-row retention, working configuration and
    // reachable destinations remain necessary for delivery to complete.
    state.relay.wake();

    // 303, so a browser re-reads the article with a GET. The response itself
    // is `no_store` and carries no `Cache-Group-Invalidation`: see the module
    // docs on why this example refuses the piggyback binding.
    Ok((
        StatusCode::SEE_OTHER,
        [(header::LOCATION, format!("/article/{id}"))],
        Delivery::new(format!(
            "updated; invalidation intent {} committed with it\n",
            staged.intent_id
        ))
        .cache(CachePolicy::no_store()),
    )
        .into_response())
}

/// `GET /healthz` — readiness only.
async fn healthz(State(state): State<AppState>) -> Result<Response, AppError> {
    sqlx::query("SELECT 1").execute(&state.pool).await?;
    Ok(Delivery::new("ok")
        .cache(CachePolicy::no_store())
        .into_response())
}

/// `GET /admin/relay` — is the relay delivering, and how deep is the backlog?
async fn relay_status(State(state): State<AppState>) -> Result<Response, AppError> {
    let pending = crate::outbox::pending_count(&state.pool).await?;
    let running = state.relay.is_running();
    Ok(Delivery::new(format!(
        "relay={} pending={pending}\n",
        if running { "running" } else { "paused" }
    ))
    .cache(CachePolicy::no_store())
    .into_response())
}

/// `POST /admin/relay/pause`.
async fn relay_pause(State(state): State<AppState>) -> Response {
    state.relay.pause();
    Delivery::new("relay=paused\n")
        .cache(CachePolicy::no_store())
        .into_response()
}

/// `POST /admin/relay/resume`.
async fn relay_resume(State(state): State<AppState>) -> Response {
    state.relay.resume();
    Delivery::new("relay=running\n")
        .cache(CachePolicy::no_store())
        .into_response()
}

/// Build the router.
///
/// `admin_control` mounts `GET /admin/relay` and
/// `POST /admin/relay/{pause,resume}`. It is off unless asked for: the switch
/// exists to make the demonstration's "the delivery process is not running"
/// act real, and an unauthenticated pause switch is not something to leave
/// mounted by default just because it is convenient here.
pub fn router(state: AppState, admin_control: bool) -> Router {
    let mut router = Router::new()
        .route("/", get(index))
        .route("/article/{id}", get(article))
        .route("/article/{id}/edit", get(edit_form).post(edit_submit))
        .route("/healthz", get(healthz));

    if admin_control {
        router = router
            .route("/admin/relay", get(relay_status))
            .route("/admin/relay/pause", post(relay_pause))
            .route("/admin/relay/resume", post(relay_resume));
    }

    router
        .with_state(state)
        // Exactly one layer writes RADIS headers, after the handler and
        // before the client. No vendor compatibility profile here: this
        // example is about durability, not about emission — `axum-site` is
        // where the header spellings are on show.
        .layer(RadisLayer::new())
}
