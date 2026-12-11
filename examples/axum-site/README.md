# `axum-site`

A small Axum 0.8 app demonstrating `radis-tower`: an article page, an index
page, an edit endpoint that invalidates both, and a `no_store` account page.
State is a plain `Mutex<HashMap<u64, String>>` in memory, seeded with two
articles — the `POST /article/{id}/edit` route actually rewrites it, so the
demo is honest: edit an article, then re-fetch it, and you get the new text.

## Run it

```sh
cargo run -p axum-site
```

This binds `127.0.0.1:3000` and prints the routes plus a set of `curl -i`
commands (`-i` prints response headers, which is the whole point of the
demo). The router is wrapped in a single `RadisLayer` configured with the
`VarnishXkey` compatibility profile, so every response below carries both the
standard RADIS headers and the vendor `xkey` header.

## Routes and headers

### `GET /article/{id}` — public, browser 30s / shared 10m

```sh
curl -i http://127.0.0.1:3000/article/1
```

```
HTTP/1.1 200 OK
content-type: text/html; charset=utf-8
cache-control: public, max-age=30
cdn-cache-control: max-age=600
cache-groups: "article:1", "articles:index"
xkey: article:1 articles:index
```

### `GET /` — article index, shared cache only, 1m

```sh
curl -i http://127.0.0.1:3000/
```

```
HTTP/1.1 200 OK
content-type: text/html; charset=utf-8
cache-control: public
cdn-cache-control: max-age=60
cache-groups: "articles:index"
xkey: articles:index
```

### `GET /account` — never cached

```sh
curl -i http://127.0.0.1:3000/account
```

```
HTTP/1.1 200 OK
content-type: text/html; charset=utf-8
cache-control: no-store
```

### `POST /article/{id}/edit` — mutates state, invalidates both groups

```sh
curl -i -X POST --data 'edited!' http://127.0.0.1:3000/article/1/edit
```

```
HTTP/1.1 200 OK
content-type: text/plain; charset=utf-8
cache-control: no-store
cache-group-invalidation: "article:1", "articles:index"
```

Re-fetching `GET /article/1` afterwards returns `<h1>Article 1</h1><p>edited!</p>` —
the same in-process `HashMap` the GET handler reads, so the invalidation
header is not just decoration.

### `GET /article/999` (unknown id) — 404, never cached

```
HTTP/1.1 404 Not Found
cache-control: no-store
```

## What to notice

The article page shows a **split** freshness lifetime: `Cache-Control:
public, max-age=30` tells the browser to hold it for 30 seconds, while
`CDN-Cache-Control: max-age=600` tells an edge that understands RFC 9213 to
hold it ten times longer — one `CachePolicy` declaration, two audiences, no
duplicated logic. The index page shows the opposite case: only a shared TTL
is set (`shared_ttl(minutes(1))` with no `browser_ttl`), so `Cache-Control`
carries no `max-age` at all, while `radis-http` emits `Cache-Control:
public`. This does not require browsers to revalidate every use: absent an
explicit freshness lifetime, HTTP can permit heuristic freshness. Use an
explicit browser policy when the application needs one; the shared TTL alone
does not establish it.

The `POST` response is where `no_store` and `Cache-Group-Invalidation` meet:
`no_store` suppresses `Cache-Groups` (a response that must never be stored
has no group membership to declare), but it does **not** suppress
`Cache-Group-Invalidation` — the edit response itself is never cached, yet it
still tells each participating cache on the response path which groups
were invalidated. That asymmetry is
deliberate (see `radis-http`'s emission rules) and is exactly what lets a
mutating endpoint stay uncacheable while still driving invalidation.
