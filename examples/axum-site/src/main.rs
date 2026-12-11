//! RADIS + Axum demo: an article site whose caching, grouping, and
//! invalidation are declared in the handlers, not in a CDN dashboard.
//!
//! Run with `cargo run -p axum-site`, then see the printed `curl` commands
//! (or `examples/axum-site/README.md`) to inspect the emitted headers.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use radis_core::{CachePolicy, Group, GroupError, IntoGroup, minutes, seconds};
use radis_http::Compatibility;
use radis_tower::{Delivery, RadisLayer};

/// A typed article identifier — the recommended pattern for group names
/// instead of hand-writing `"article:{id}"` at every call site.
struct ArticleId(u64);

impl IntoGroup for ArticleId {
    fn into_group(self) -> Group {
        // `article:<u64>` is always valid ASCII well within the length
        // limit, so this cannot fail.
        Group::new(format!("article:{}", self.0)).expect("well-formed group")
    }
}

/// The group every article-list-shaped response belongs to.
fn index_group() -> Result<Group, GroupError> {
    Group::new("articles:index")
}

/// Escape the five HTML-significant characters before interpolating
/// user-controlled text into an `Html` response.
///
/// This is the safe pattern the whole example follows: every place below
/// that builds an `Html<String>` from stored article text calls this first.
/// A real app should prefer a template engine (e.g. Askama) with
/// autoescaping, but a tiny local escaper keeps this demo dependency-free
/// while still not shipping stored XSS.
fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

#[derive(Clone)]
struct AppState {
    articles: Arc<Mutex<HashMap<u64, String>>>,
}

async fn list_articles(State(state): State<AppState>) -> Delivery<Html<String>> {
    let articles = state.articles.lock().unwrap();
    let mut ids: Vec<_> = articles.keys().copied().collect();
    ids.sort_unstable();
    let items: String = ids
        .iter()
        .map(|id| format!("<li><a href=\"/article/{id}\">article {id}</a></li>"))
        .collect();
    let body = Html(format!("<h1>Articles</h1><ul>{items}</ul>"));

    // Shared cache only: the edge may serve this for a minute, but browsers
    // always revalidate (no `browser_ttl`) since the list changes often.
    Delivery::new(body)
        .cache(CachePolicy::public().shared_ttl(minutes(1)))
        .group(index_group().expect("well-formed group"))
}

async fn get_article(State(state): State<AppState>, Path(id): Path<u64>) -> Response {
    let articles = state.articles.lock().unwrap();
    match articles.get(&id) {
        Some(text) => {
            // Article text is user-controlled (edited via POST below), so it
            // must be escaped before interpolation into HTML — never trust
            // stored content to be safe just because it came from our own DB.
            let body = Html(format!("<h1>Article {id}</h1><p>{}</p>", escape_html(text)));
            // Belongs to both its own group and the index group: editing
            // this article, or the index changing, can each invalidate it.
            Delivery::new(body)
                .cache(
                    CachePolicy::public()
                        .browser_ttl(seconds(30))
                        .shared_ttl(minutes(10)),
                )
                .group(ArticleId(id))
                .group(index_group().expect("well-formed group"))
                .into_response()
        }
        None => (
            StatusCode::NOT_FOUND,
            Delivery::new(Html("<h1>Not found</h1>".to_string())).cache(CachePolicy::no_store()),
        )
            .into_response(),
    }
}

async fn edit_article(
    State(state): State<AppState>,
    Path(id): Path<u64>,
    new_text: String,
) -> Delivery<&'static str> {
    state.articles.lock().unwrap().insert(id, new_text);

    // The edit response itself must never be cached, but it still announces
    // which groups just went stale (spec: `Cache-Group-Invalidation`).
    Delivery::new("updated")
        .cache(CachePolicy::no_store())
        .invalidates(ArticleId(id))
        .invalidates(index_group().expect("well-formed group"))
}

async fn account() -> Delivery<Html<&'static str>> {
    Delivery::new(Html("<h1>Account</h1><p>Private, per-user content.</p>"))
        .cache(CachePolicy::no_store())
}

fn seeded_state() -> AppState {
    let mut seed = HashMap::new();
    seed.insert(
        1,
        "RADIS lets applications declare delivery intent.".to_string(),
    );
    seed.insert(2, "Cache-Groups make invalidation precise.".to_string());
    AppState {
        articles: Arc::new(Mutex::new(seed)),
    }
}

fn app(state: AppState) -> Router {
    Router::new()
        .route("/", get(list_articles))
        .route("/article/{id}", get(get_article))
        .route("/article/{id}/edit", post(edit_article))
        .route("/account", get(account))
        .with_state(state)
        // One vendor profile alongside the standard headers, to show both.
        .layer(RadisLayer::new().with_compat(&[Compatibility::VarnishXkey]))
}

#[tokio::main]
async fn main() {
    let app = app(seeded_state());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000")
        .await
        .unwrap();
    println!("radis axum-site listening on http://127.0.0.1:3000");
    println!();
    println!("routes:");
    println!("  GET  /                    article list (shared cache, 1m)");
    println!("  GET  /article/{{id}}        one article  (browser 30s / shared 10m)");
    println!("  POST /article/{{id}}/edit   edit an article (no_store + invalidation)");
    println!("  GET  /account              per-user page (no_store)");
    println!();
    println!("try (curl -i shows headers):");
    println!("  curl -i http://127.0.0.1:3000/article/1");
    println!("  curl -i http://127.0.0.1:3000/");
    println!("  curl -i http://127.0.0.1:3000/account");
    println!("  curl -i -X POST --data 'edited!' http://127.0.0.1:3000/article/1/edit");
    println!("  curl -i http://127.0.0.1:3000/article/1   # now reflects the edit");

    axum::serve(listener, app).await.unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[test]
    fn escape_html_covers_the_five_significant_characters() {
        assert_eq!(
            escape_html(r#"<script>alert('xss')&"quote"</script>"#),
            "&lt;script&gt;alert(&#39;xss&#39;)&amp;&quot;quote&quot;&lt;/script&gt;"
        );
        assert_eq!(escape_html("plain text"), "plain text");
    }

    /// EXAMPLE-01 regression: posting a script payload as article text must
    /// never come back unescaped in the rendered `<p>` — this was a live,
    /// exploitable stored-XSS in this example prior to the fix.
    #[tokio::test]
    async fn edited_article_text_is_escaped_on_render() {
        let payload = "<script>alert('xss')</script>";
        let app = app(seeded_state());

        let edit_request = Request::builder()
            .method("POST")
            .uri("/article/1/edit")
            .header("content-type", "text/plain")
            .body(Body::from(payload))
            .unwrap();
        let edit_response = app.clone().oneshot(edit_request).await.unwrap();
        assert_eq!(edit_response.status(), StatusCode::OK);

        let get_request = Request::builder()
            .method("GET")
            .uri("/article/1")
            .body(Body::empty())
            .unwrap();
        let get_response = app.oneshot(get_request).await.unwrap();
        assert_eq!(get_response.status(), StatusCode::OK);

        let body_bytes = get_response.into_body().collect().await.unwrap().to_bytes();
        let body_text = String::from_utf8(body_bytes.to_vec()).unwrap();

        assert!(
            !body_text.contains("<script>"),
            "raw script tag leaked into rendered HTML: {body_text}"
        );
        assert!(
            body_text.contains("&lt;script&gt;alert(&#39;xss&#39;)&lt;/script&gt;"),
            "expected escaped payload in body: {body_text}"
        );
    }
}
