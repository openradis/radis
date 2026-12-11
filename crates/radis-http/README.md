# radis-http

The codec for the RADIS delivery contract: a `radis_core::DeliveryPolicy`
in, HTTP headers out — and the reverse, for the consumer/cache side. Pure
functions only: no I/O, no async. It emits and parses the RADIS-profiled
fields from RFC 9111, RFC 9213 and RFC 9875 — Structured Fields per RFC 8941
for `CDN-Cache-Control` and RFC 9651 for the group fields — checked by the
profile's conformance vectors.

```console
cargo add radis-core@0.1 radis-http@0.1 http@1
```

```rust
use http::HeaderMap;
use radis_core::{CachePolicy, DeliveryPolicy, minutes, seconds};
use radis_http::{emit, Compatibility};

let policy = DeliveryPolicy::new(
    CachePolicy::public()
        .browser_ttl(seconds(30))
        .shared_ttl(minutes(10)),
)
.group("article:9281");

let mut headers = HeaderMap::new();
emit(&policy, &[Compatibility::FastlySurrogateKey], &mut headers);

assert_eq!(headers["cache-control"], "public, max-age=30");
assert_eq!(headers["cdn-cache-control"], "max-age=600");
assert_eq!(headers["cache-groups"], "\"article:9281\"");
assert_eq!(headers["surrogate-key"], "article:9281");
```

See [github.com/openradis/radis](https://github.com/openradis/radis) for
the reference implementation and
[radis-spec](https://github.com/openradis/radis-spec) for the
language-neutral delivery profile and conformance vectors this crate is
tested against.

Licensed under MIT OR Apache-2.0, at your option.
