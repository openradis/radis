//! `radis-http`: the codec — policy ⇄ headers.
//!
//! This crate turns a [`radis_core::DeliveryPolicy`] into the HTTP headers the
//! [RADIS delivery profile](https://github.com/openradis/radis-spec/blob/main/spec/delivery-profile.md)
//! defines, and parses those headers back into typed groups on the
//! consumer/cache side. It is standards-compliant (RFC 9111, RFC 9213,
//! RFC 9875, RFC 9651) and is **the codec: no I/O, no async** — every
//! function here is a pure, synchronous transformation between typed
//! policy and header strings. It hand-rolls the small RFC 9651
//! `sf-list`-of-`sf-string` codec this profile needs rather than depending
//! on a general Structured Fields implementation, to keep the dependency
//! tree minimal. The profile's normative prose defines correct behavior;
//! the conformance vectors in `conformance/` test this crate against it, and
//! a vector that contradicts the prose is the defect (profile §8.3.1).
//!
//! # Layout
//!
//! - [`emit`] writes every header a [`radis_core::DeliveryPolicy`] calls for
//!   into an [`http::HeaderMap`], appending rather than replacing.
//! - The individual emitter functions — [`cache_control_value`],
//!   [`cdn_cache_control_value`], [`cache_groups_value`],
//!   [`cache_group_invalidation_value`] — are what [`emit`] is built from,
//!   and are useful standalone if you are not working with
//!   [`http::HeaderMap`] directly.
//! - [`parse_cache_groups`] and [`parse_cache_group_invalidation`] are the
//!   consumer/cache-side counterpart: header value in, ordered
//!   [`radis_core::Group`] list (or a diagnosable [`ParseError`]) out.
//! - [`Compatibility`], passed to [`emit`] via its `compat` parameter,
//!   requests additive vendor-compatibility headers (`Cache-Tag`,
//!   `Surrogate-Key`, `xkey`) alongside the standard ones. `emit` is
//!   best-effort here and silently skips a group name it cannot carry;
//!   [`Compatibility::check`] is the strict counterpart — call it (e.g. in
//!   CI) to find out ahead of time exactly what `emit` would skip, and
//!   why, instead of discovering a quietly incomplete vendor purge graph
//!   in production.
//!
//! # Conformance
//!
//! `tests/conformance.rs` loads the four static suites packaged in
//! `tests/conformance/` and checks this crate's emitters and parsers. CI
//! compares those copies with the canonical `conformance/` vectors. The
//! delivery profile names that test *a* reference conformance runner
//! (spec §8.3) — the first implementation of those
//! checks, not the definition of them.
//!
//! **`spec/delivery-profile.md`'s prose is authoritative** (spec §8.3.1).
//! The vectors, this crate, and that test all exist to satisfy and to test
//! it. If a vector contradicts the spec's normative rules the vector is
//! wrong; if this crate or its runner does, the code is wrong. An earlier
//! revision of the spec said the runner won such a disagreement; that
//! inversion is withdrawn.
//!
//! # Example
//!
//! ```
//! use http::HeaderMap;
//! use radis_core::{CachePolicy, DeliveryPolicy, minutes, seconds};
//! use radis_http::{emit, Compatibility};
//!
//! let policy = DeliveryPolicy::new(
//!     CachePolicy::public()
//!         .browser_ttl(seconds(30))
//!         .shared_ttl(minutes(10)),
//! )
//! .group("article:9281");
//!
//! let mut headers = HeaderMap::new();
//! emit(&policy, &[Compatibility::FastlySurrogateKey], &mut headers);
//!
//! assert_eq!(headers["cache-control"], "public, max-age=30");
//! assert_eq!(headers["cdn-cache-control"], "max-age=600");
//! assert_eq!(headers["cache-groups"], "\"article:9281\"");
//! assert_eq!(headers["surrogate-key"], "article:9281");
//! ```

#![deny(missing_docs)]
#![forbid(unsafe_code)]

mod cache_control;
mod emit;
mod groups;
mod origin;
mod sfstring;
mod vendor;

pub use cache_control::{cache_control_value, cdn_cache_control_value};
pub use emit::emit;
pub use groups::{
    ParseError, cache_group_invalidation_value, cache_groups_value, parse_cache_group_invalidation,
    parse_cache_groups,
};
pub use origin::{
    MAX_INVALIDATION_ORIGIN_FIELD_BYTES, OriginError, OriginFieldError, UriOrigin,
    invalidation_origin_value, parse_invalidation_origin_field,
};
pub use vendor::{
    Compatibility, GroupCompatibility, NotPortableReason, Representability, SizeReport,
    UnrepresentableReason, VendorCompatibilityReport,
};

/// Complete set of fields owned by policy emission, including compatibility fields.
/// Replacing a policy must clear these fields before applying the new output.
pub const POLICY_HEADER_NAMES: &[&str] = &[
    "cache-control",
    "cdn-cache-control",
    "cache-groups",
    "cache-group-invalidation",
    "cache-tag",
    "surrogate-key",
    "xkey",
];
