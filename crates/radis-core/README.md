# radis-core

The RADIS contract: typed, portable HTTP delivery semantics. This is the
vocabulary an application uses to declare how a response may be **cached,
grouped, and invalidated** — `CachePolicy`, `Group`, `DeliveryPolicy`,
`Invalidation` — without saying anything about HTTP itself. No I/O, no
async, zero non-`std` dependencies, `#![forbid(unsafe_code)]`.

```console
cargo add radis-core@0.1
```

```rust
use radis_core::{CachePolicy, DeliveryPolicy, minutes, seconds};

let policy = DeliveryPolicy::new(
    CachePolicy::public()
        .browser_ttl(seconds(30))
        .shared_ttl(minutes(10))
        .stale_while_revalidate(minutes(5)),
)
.group("article:9281");

assert_eq!(policy.groups.len(), 1);
```

Turning this vocabulary into wire headers is `radis-http`'s job; wiring it
into a framework is `radis-tower`'s. See
[github.com/openradis/radis](https://github.com/openradis/radis) for the
reference implementation and [radis-spec](https://github.com/openradis/radis-spec)
for the language-neutral delivery profile this crate implements.

Licensed under MIT OR Apache-2.0, at your option.
