# radis-tower

Tower integration for the RADIS delivery contract. `RadisLayer` wraps a
`tower::Service` stack and calls `radis_http::emit` exactly once, after a
handler runs, turning any `DeliveryPolicy` a handler attached to its
response into real headers. `Delivery<T>` is sugar for building that
policy; enable the `axum` feature for its `IntoResponse` impl.

For the framework-neutral API used below:

```console
cargo add radis-core@0.1 radis-tower@0.1 tower@0.5 http@1
```

For `Delivery<T>` in an Axum application, also enable the integration:

```console
cargo add radis-tower@0.1 --features axum
```

The declaration is authoritative: the layer replaces any pre-existing
RADIS standard headers and the known `Cache-Tag`, `Surrogate-Key`, and
`xkey` compatibility headers rather than appending behind stale values.
Replacement is transactional, so a response at the HTTP header-map limit is
left unchanged instead of panicking or exposing only part of the policy.

```rust
use http::{Request, Response};
use radis_core::{CachePolicy, DeliveryPolicy, seconds};
use radis_tower::RadisLayer;
use std::convert::Infallible;
use tower::{Layer, Service, ServiceExt, service_fn};

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let handler = service_fn(|_req: Request<()>| async {
    let mut res = Response::new("hello");
    let policy = DeliveryPolicy::new(CachePolicy::public().browser_ttl(seconds(30)))
        .group("article:9281");
    res.extensions_mut().insert(policy);
    Ok::<_, Infallible>(res)
});

let mut service = RadisLayer::new().layer(handler);
let res = service.ready().await.unwrap().call(Request::new(())).await.unwrap();

assert_eq!(res.headers()["cache-control"], "public, max-age=30");
# }
```

See [github.com/openradis/radis](https://github.com/openradis/radis) for
the reference implementation and
[radis-spec](https://github.com/openradis/radis-spec) for the
language-neutral delivery profile this crate helps producers speak.

Licensed under MIT OR Apache-2.0, at your option.
