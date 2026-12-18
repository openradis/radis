# RADIS

**Rust Application Delivery Intent Stack** — the producer crates.

> Own your delivery.

Applications declare delivery intent. Operators choose infrastructure.
HTTP is the interoperability boundary. This repository contains the Rust
producer SDK and examples; the SDK is optional for applications that emit
HTTP directly. The reference consumer lives in `radis-edge`.

```text
 Application
     │
     │  Cache-Control
     │  CDN-Cache-Control
     │  Cache-Groups
     ▼
 RADIS Edge
     │
     ├── cache
     ├── collapse
     ├── stale-while-revalidate
     ├── stale-if-error
     └── group invalidation
     │
     ▼
   Origin
```

Your application declares its delivery semantics using portable HTTP. The
edge obeys them. You can own both ends — this repo provides the producer
SDK; [`radis-edge`](https://github.com/openradis/radis-edge) is the
reference consumer.

Reference implementation written in Rust.

The stampede demonstration records a historical single-cold-key workload:
10,000 requests, one origin render, zero errors, with a 200 ms simulated
origin delay on one machine. Later arrivals can be cache hits. This is not
a general throughput promise; see the
[recorded conditions](https://github.com/openradis/radis-edge/blob/main/demo/stampede/README.md).
A CI result applies only to the revision and lane actually executed.

## Declare intent in code

```rust
use radis_core::{CachePolicy, minutes, seconds};
use radis_tower::Delivery;

async fn article(Path(id): Path<Uuid>) -> Delivery<Html<String>> {
    let page = render_article(id).await;

    Delivery::new(page)
        .cache(
            CachePolicy::public()
                .browser_ttl(seconds(30))
                .shared_ttl(minutes(10))
                .stale_while_revalidate(minutes(5)),
        )
        .group(ArticleId(id))
}
```

The policy emits these HTTP response fields (illustrative excerpt):

```http
Cache-Control: public, max-age=30, stale-while-revalidate=300
CDN-Cache-Control: max-age=600, stale-while-revalidate=300
Cache-Groups: "article:9281"
```

When the article changes, one response (or one out-of-band request)
carrying `Cache-Group-Invalidation: "article:9281"` invalidates dependent
responses at participating caches within the same URI origin. Later reads
through those caches cannot reuse an invalidated representation until the
origin validates or replaces it, including during an outage. Browser and
framework-internal caches are separate layers: the 30-second browser
lifetime above still applies. A response already being fetched
at acknowledgment may finish; the fence governs subsequent cache reuse.
Retained validators can avoid retransmitting an unchanged body with a `304`.
Ordinary expiry permits the stale service selected by the profile and
declared policy; explicit invalidation withdraws that permission.

## Install

```toml
[dependencies]
radis-core = "0.1"
radis-http = "0.1"
radis-tower = { version = "0.1", features = ["axum"] }
```

[radis-core](https://crates.io/crates/radis-core/0.1.0),
[radis-http](https://crates.io/crates/radis-http/0.1.0) and
[radis-tower](https://crates.io/crates/radis-tower/0.1.0) are available
on crates.io at version `0.1.0`. To test a cache with `radis-check` or
run the local demo, see the [installation guide](https://openradis.org/install.html).

To build the same SDK release from Git, use these dependencies or clone
the repository at `v0.1.0` and run the examples below.

```toml
[dependencies]
radis-core = { git = "https://github.com/openradis/radis", tag = "v0.1.0" }
radis-http = { git = "https://github.com/openradis/radis", tag = "v0.1.0" }
radis-tower = { git = "https://github.com/openradis/radis", tag = "v0.1.0", features = ["axum"] }
```

## Quickstart

```console
$ git clone https://github.com/openradis/radis
$ cd radis
$ cargo run -p axum-site
$ curl -i http://127.0.0.1:3000/article/1
```

[`examples/axum-site/`](examples/axum-site/) is the smallest complete
demonstration: an article page, an index page, an edit endpoint that
invalidates both, and a `no_store` account page, wired through a single
`RadisLayer`. See its [README](examples/axum-site/README.md) for every
route and the headers each one emits.

To see a cache enforce the declarations, follow the existing
[`radis-edge` walkthrough](https://github.com/openradis/radis-edge/blob/main/demo/README.md).
It checks the old/new article bodies around invalidation and an origin
outage. The automatic run uses 2,000 requests for one cold key; it is
separate from the historical 10,000-request measurement. You do not need
sync, PostgreSQL or the checker for that first run.

## Committed state, committed delivery intent

A cache is only as correct as its invalidations, and an invalidation that
lives in a network call can be lost by almost anything: a crash just after
the commit, an edge that was unreachable for the two seconds that mattered,
a mutation that never traversed the cache at all.

[`examples/fullstack-postgres/`](examples/fullstack-postgres/) solves that
the boring, durable way. Editing an article runs **one** Postgres
transaction that updates the article *and* records the RADIS invalidation
intent, so the two commit together or not at all; a relay delivers the
recorded intent to the edge's out-of-band invalidation endpoint afterwards,
at-least-once, whenever the edge happens to be reachable. No network call
ever happens inside the transaction — by construction, and there is a test
that fails if that changes.

```console
$ docker compose -f examples/fullstack-postgres/docker-compose.yml up -d --wait
$ DATABASE_URL=postgres://radis:radis@127.0.0.1:5432/radis cargo test -p fullstack-postgres
```

That runs the durability suite against Postgres alone — atomicity, and the
case where the edge is simply unreachable. The two tests that also drive a
real child `radis-edge` process (delayed delivery arriving on its own,
logical idempotence under repeated delivery) look for a `radis-edge` binary via
`RADIS_EDGE_BIN`, and skip themselves, loudly, if neither that nor a
`radis-edge` crate to build is available — there is no `radis-edge` crate
in this repo, so that's the expected outcome here. Build one from
[`radis-edge`](https://github.com/openradis/radis-edge) and point
`RADIS_EDGE_BIN` at it (or run the nine-act narrated walkthrough,
[`walkthrough.sh`](examples/fullstack-postgres/walkthrough.sh), which
needs the same binary) to see all of it, including watching Postgres hold
the new article and an undelivered invalidation from the same commit while
the edge still serves yesterday's bytes, then converge on its own once the
relay resumes. **The edit and its intent commit atomically.** Retention
depends on database durability and outbox retention; delivery requires a
functioning relay, reachable edge and valid authorization.

## Why

Applications increasingly describe critical delivery behavior — caching
rules, purge relationships, overload handling — inside proprietary CDN
control planes. That knowledge belongs in the application, expressed
once, portable across infrastructure.

Recent HTTP standards finally make this possible without vendor lock-in:

| Concept              | Standard                                          |
| -------------------- | ------------------------------------------------- |
| Freshness            | `Cache-Control` (RFC 9111)                        |
| Edge-targeted TTLs   | `CDN-Cache-Control` (RFC 9213)                    |
| Response grouping    | `Cache-Groups` (RFC 9875)                         |
| Group invalidation   | `Cache-Group-Invalidation` (RFC 9875)             |
| Cache observability  | `Cache-Status` (RFC 9211)                         |

Standards where standards exist; minimal extensions where they
deliberately stop. Where you already use a CDN's tags, compatibility profiles
additionally emit `Cache-Tag` (Cloudflare), `Surrogate-Key` (Fastly),
or `xkey` (Varnish) from the same declaration. Tag emission is not a
verified purge integration: purging still uses that product's own API and
acknowledgment semantics.

## The stack

RADIS is five repos, each answering one question. This one answers: *how
does a Rust application produce RADIS intent?*

| Repo | Question | What it is |
| --- | --- | --- |
| [`radis-spec`](https://github.com/openradis/radis-spec) | What is RADIS? | The delivery profile: the language-neutral contract, and the full conformance suite (vector + behavioral). |
| **`radis`** (this repo) | How does a Rust app produce RADIS intent? | `radis-core`, `radis-http`, `radis-tower`, and the examples below. |
| [`radis-edge`](https://github.com/openradis/radis-edge) | How do I operate a sovereign RADIS consumer? | The reference edge (Pingora-based): cache, collapse, stale serving, group invalidation, truthful `Cache-Status`. |
| [`radis-check`](https://github.com/openradis/radis-check) | Does this consumer obey RADIS? | A behavioral conformance runner any cache — Rust or not — can be pointed at. |
| [`radis-sync`](https://github.com/openradis/radis-sync) | How do I propagate intent across many sovereign edges? | Stateless invalidation fan-out for edge fleets. |

Inside this repo:

| Crate / dir | What it is |
| --- | --- |
| `radis-core`  | The vocabulary: `CachePolicy`, `Group`, `Invalidation`. No I/O, no framework, zero dependencies. |
| `radis-http`  | The codec: policy ⇄ HTTP headers. Profile emission and parsing checked by the conformance vectors, plus vendor compatibility emission. |
| `radis-tower` | Ergonomics: a Tower layer and `Delivery<T>` response wrapper. Works with Axum out of the box. |
| [`examples/axum-site/`](examples/axum-site/) | The smallest complete demonstration of `radis-tower`. |
| [`examples/fullstack-postgres/`](examples/fullstack-postgres/) | The durability slice: committed state, committed delivery intent. |
| [`conformance/`](conformance/) | A vendored, byte-identical copy of the wire-level vectors `radis-http`'s tests run against. Canonical home: `radis-spec`. |

The Rust crates are the contract's reference implementation, not its
definition. Conformance is role-specific: a **producer** in any language
earns it mechanism by mechanism, by passing the corresponding
`conformance/*.json` emission vectors (spec §8.1) — no permission needed,
no language second-class. A **consumer** earns the name "RADIS Consumer
Profile 0.1" only by passing both the complete `parsing-groups.json` suite
through its own parser and the complete canonical behavioral suite against
the same build and configuration (spec §8.4), plus all applicable normative
obligations. `radis-check` produces a verdict for the behavioral half only
and reports the profile `NOT EVALUATED`. The
reference edge is deliberately the harshest consumer of these public
libraries — it parses groups with `radis-http`, never with a private
dialect.

## Principles

1. **The application owns the semantics.** The edge does not decide what
   an `Article` or an `Account` means.
2. **The operator owns the infrastructure.** Nothing requires a hosted
   service; the complete stack is self-hostable.
3. **HTTP is the interoperability boundary.** Standards where standards
   exist; invention only where they deliberately stop.

## Development checks

The checked-in `Cargo.lock` fixes the dependency graph used by this
workspace's tests, examples and advisory checks. Use `cargo test --workspace
--locked` on stable Rust. The three SDK libraries retain their Rust 1.85
minimum; the examples track stable. Library consumers resolve their own
application dependencies and are not constrained by this workspace lockfile.

## Status

In this repo: `radis-core`, `radis-http`, and `radis-tower` are a
completed vertical slice — contract, codec, and Tower/Axum integration —
covered by the conformance suite vendored in `conformance/`, and exercised
end to end by two examples, including the Postgres durability slice above.
All three crates share the same release version.

What completes the picture lives in the sibling repos: the reference edge
and its enforced collapse and admission invariants
([`radis-edge`](https://github.com/openradis/radis-edge)), the behavioral
conformance runner ([`radis-check`](https://github.com/openradis/radis-check)),
and multi-edge invalidation fan-out
([`radis-sync`](https://github.com/openradis/radis-sync)). Vendor purge-API
adapters live outside the conformant stack, in the experimental, unreleased
[`radis-vendor`](https://github.com/openradis/radis-vendor) (no live-account
verification); see the spec's "Out of scope" section (`radis-spec`) for why.

*RADIS also happens to be French for radish: small, sharp, and it grows
anywhere.*

## License

MIT OR Apache-2.0, at your option.

---

Issues and pull requests are welcome here; this public repository is
canonical (see [`CONTRIBUTING.md`](CONTRIBUTING.md)).
