//! The top-level [`emit`] function: policy in, every applicable header out.

use http::{HeaderMap, HeaderName, HeaderValue};
use radis_core::DeliveryPolicy;

use crate::vendor::vendor_value;
use crate::{
    Compatibility, cache_control_value, cache_group_invalidation_value, cache_groups_value,
    cdn_cache_control_value,
};

/// Emit every header this profile defines for `policy` into `headers`,
/// appending rather than replacing.
///
/// "Appending" matches [`HeaderMap::append`] semantics: if `headers` already
/// carries one of these header names (from other middleware, or from a
/// previous call to `emit`), this adds another occurrence rather than
/// overwriting it. Callers that want replace semantics should clear the
/// relevant header names first.
///
/// What gets emitted, per policy and `compat` (see the individual emitter
/// functions for the exact rules):
///
/// - `Cache-Control` — always ([`cache_control_value`], spec §3.1).
/// - `CDN-Cache-Control` — when an explicit shared policy is not redundant
///   ([`cdn_cache_control_value`], spec §3.2).
/// - `Cache-Groups` — when `policy.groups` is non-empty and the policy is
///   not `no_store` ([`cache_groups_value`], spec §3.3.1).
/// - `Cache-Group-Invalidation` — when `policy.invalidates` is non-empty,
///   regardless of `no_store` ([`cache_group_invalidation_value`], spec
///   §3.3.2).
/// - one additional header per entry in `compat`, under the same
///   `no_store`/emptiness suppression as `Cache-Groups` (spec §3.3.5). This
///   is best-effort: a group name that a vendor's syntax cannot carry is
///   silently skipped for that header only (spec §3.3.5 rule 3). Call
///   [`Compatibility::check`] — not this function — to find out ahead of
///   time exactly what would be skipped and why; wiring that into CI is
///   how an application catches a vendor-side purge-graph gap before it
///   ships, since `emit` itself is not designed to fail.
///
/// # Panics
///
/// Never. Every value this function builds is guaranteed to be printable
/// ASCII by [`radis_core::Group`]'s and [`radis_core::CachePolicy`]'s own
/// validation (see their docs), which is always a valid [`HeaderValue`];
/// and every insertion uses [`HeaderMap::try_append`], so a `headers` that
/// has reached [`HeaderMap`]'s maximum size (32,768 entries) cannot panic
/// this function either.
///
/// # Behavior on a full header map
///
/// [`HeaderMap::append`] *panics* once a map holds 32,768 entries. That is
/// a state no response this crate builds can reach on its own — it takes a
/// caller handing in an already-saturated map — but "never panics" has to
/// be true for every caller state, not the expected one. So each header is
/// appended fallibly, and a header that cannot be appended is **skipped**:
/// `emit` returns normally, having written as many of the profile's
/// headers as the map had room for.
///
/// Skipping is the honest failure mode here rather than the safe one, and
/// the caller — not this function — is the one that can tell the
/// difference. A change in [`HeaderMap::len`] does not establish that every
/// field was inserted. A caller that requires a complete policy should emit
/// into a fresh map and apply the replacement transactionally, preserving
/// the original headers if insertion fails (as `radis-tower` does).
///
/// # Examples
///
/// ```
/// use http::HeaderMap;
/// use radis_core::{CachePolicy, DeliveryPolicy, minutes, seconds};
/// use radis_http::{emit, Compatibility};
///
/// let policy = DeliveryPolicy::new(
///     CachePolicy::public()
///         .browser_ttl(seconds(30))
///         .shared_ttl(minutes(10)),
/// )
/// .group("article:9281");
///
/// let mut headers = HeaderMap::new();
/// emit(&policy, &[Compatibility::FastlySurrogateKey], &mut headers);
///
/// assert_eq!(headers["cache-control"], "public, max-age=30");
/// assert_eq!(headers["cdn-cache-control"], "max-age=600");
/// assert_eq!(headers["cache-groups"], "\"article:9281\"");
/// assert_eq!(headers["surrogate-key"], "article:9281");
/// ```
///
/// A `no_store` policy suppresses `Cache-Groups` and vendor headers, but not
/// `Cache-Group-Invalidation`:
///
/// ```
/// use http::HeaderMap;
/// use radis_core::{CachePolicy, DeliveryPolicy};
/// use radis_http::emit;
///
/// let policy = DeliveryPolicy::new(CachePolicy::no_store())
///     .group("article:42")
///     .invalidates("article:42");
///
/// let mut headers = HeaderMap::new();
/// emit(&policy, &[], &mut headers);
///
/// assert_eq!(headers["cache-control"], "no-store");
/// assert!(!headers.contains_key("cache-groups"));
/// assert_eq!(headers["cache-group-invalidation"], "\"article:42\"");
/// ```
pub fn emit(policy: &DeliveryPolicy, compat: &[Compatibility], headers: &mut HeaderMap) {
    append(
        headers,
        HeaderName::from_static("cache-control"),
        cache_control_value(&policy.cache),
    );
    append(
        headers,
        HeaderName::from_static("cdn-cache-control"),
        cdn_cache_control_value(&policy.cache),
    );

    if !policy.cache.is_no_store() {
        append(
            headers,
            HeaderName::from_static("cache-groups"),
            cache_groups_value(&policy.groups),
        );
        for c in compat {
            let name = HeaderName::from_static(match c {
                Compatibility::CloudflareCacheTag => "cache-tag",
                Compatibility::FastlySurrogateKey => "surrogate-key",
                Compatibility::VarnishXkey => "xkey",
            });
            append(headers, name, vendor_value(*c, &policy.groups));
        }
    }

    append(
        headers,
        HeaderName::from_static("cache-group-invalidation"),
        cache_group_invalidation_value(&policy.invalidates),
    );
}

fn append(headers: &mut HeaderMap, name: HeaderName, value: Option<String>) {
    let Some(v) = value else { return };
    let value = HeaderValue::from_str(&v).expect(
        "radis-http: emitted value must be a valid HeaderValue; this is an invariant \
         guaranteed by radis_core::Group's and radis_core::CachePolicy's own validation",
    );
    // `HeaderMap::append` panics at 32,768 entries; `emit` documents that it
    // never panics. A map that full is a caller-supplied state this codec
    // cannot create, and there is nothing useful to do about it here, so the
    // header is dropped rather than the process. See `emit`'s
    // "Behavior on a full header map".
    let _ = headers.try_append(name, value);
}

#[cfg(test)]
mod tests {
    use super::*;
    use radis_core::{CachePolicy, seconds};

    #[test]
    fn append_semantics_add_rather_than_replace() {
        let policy = DeliveryPolicy::new(CachePolicy::public().browser_ttl(seconds(30)));
        let mut headers = HeaderMap::new();
        emit(&policy, &[], &mut headers);
        emit(&policy, &[], &mut headers);
        assert_eq!(headers.get_all("cache-control").iter().count(), 2);
    }

    #[test]
    fn vendor_headers_only_emitted_when_requested() {
        let policy = DeliveryPolicy::new(CachePolicy::public()).group("a");
        let mut headers = HeaderMap::new();
        emit(&policy, &[], &mut headers);
        assert!(headers.get("cache-tag").is_none());
        assert!(headers.get("surrogate-key").is_none());
        assert!(headers.get("xkey").is_none());
    }

    #[test]
    fn no_store_suppresses_groups_and_vendor_headers_but_not_invalidation() {
        let policy = DeliveryPolicy::new(CachePolicy::no_store())
            .group("a")
            .invalidates("b");
        let mut headers = HeaderMap::new();
        emit(
            &policy,
            &[
                Compatibility::CloudflareCacheTag,
                Compatibility::FastlySurrogateKey,
                Compatibility::VarnishXkey,
            ],
            &mut headers,
        );
        assert_eq!(headers.get("cache-control").unwrap(), "no-store");
        assert!(headers.get("cache-groups").is_none());
        assert!(headers.get("cache-tag").is_none());
        assert!(headers.get("surrogate-key").is_none());
        assert!(headers.get("xkey").is_none());
        assert_eq!(headers.get("cache-group-invalidation").unwrap(), "\"b\"");
    }

    #[test]
    fn a_saturated_header_map_skips_headers_instead_of_panicking() {
        // HTTP-03: `HeaderMap::append` panics at 32,768 entries, while
        // `emit` documents that it never panics. Fill a map to that limit
        // and prove the contract holds — no panic, and no entry lost from
        // what the caller already had.
        let mut headers = HeaderMap::new();
        let mut appended = 0usize;
        for i in 0..40_000u32 {
            let name = HeaderName::from_bytes(format!("x-filler-{i}").as_bytes()).unwrap();
            if headers
                .try_append(name, HeaderValue::from_static("1"))
                .is_err()
            {
                break;
            }
            appended += 1;
        }
        assert!(
            appended > 0 && headers.len() == appended,
            "the filler loop must have saturated the map"
        );
        let saturated_len = headers.len();

        let policy = DeliveryPolicy::new(CachePolicy::public().browser_ttl(seconds(30)))
            .group("article:42")
            .invalidates("article:43");

        // The assertion is that this call returns at all.
        emit(&policy, &[Compatibility::FastlySurrogateKey], &mut headers);

        assert_eq!(
            headers.len(),
            saturated_len,
            "nothing could be appended, and nothing the caller had was disturbed"
        );
        assert!(headers.get("cache-control").is_none());
    }

    #[test]
    fn all_emitted_values_are_valid_header_values_and_round_trip() {
        let policy = DeliveryPolicy::new(
            CachePolicy::public()
                .browser_ttl(seconds(30))
                .shared_ttl(seconds(600))
                .must_revalidate()
                .immutable()
                .stale_while_revalidate(seconds(300))
                .stale_if_error(seconds(86_400)),
        )
        .group("weird\"name\\here")
        .invalidates("other:group");

        let mut headers = HeaderMap::new();
        emit(
            &policy,
            &[
                Compatibility::CloudflareCacheTag,
                Compatibility::FastlySurrogateKey,
                Compatibility::VarnishXkey,
            ],
            &mut headers,
        );

        // Constructing every HeaderValue above without panicking is itself
        // part of the assertion; also confirm each round-trips to `&str`.
        for value in headers.values() {
            assert!(value.to_str().is_ok());
        }
        // Cache-Control, CDN-Cache-Control (30 != 600), Cache-Groups,
        // Cache-Tag, Surrogate-Key, xkey, Cache-Group-Invalidation.
        assert_eq!(headers.len(), 7);
    }
}
