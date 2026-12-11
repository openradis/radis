//! `Cache-Control` (RFC 9111) and `CDN-Cache-Control` (RFC 9213) emission
//! (spec §3.1, §3.2).

use std::time::Duration;

use radis_core::{Audience, CachePolicy};

/// The largest value this codec will emit for a delta-seconds directive:
/// RFC 9651 §3.3.1's maximum Structured Fields Integer, `10^15 - 1`.
///
/// `Duration::as_secs` returns a `u64`, so a caller can hand this codec a
/// TTL of up to about 5.8 × 10^11 years. Sixteen or more digits are not a
/// representable Structured Fields Integer, which matters directly:
/// `CDN-Cache-Control` is parsed as a Dictionary (spec §3.2.1 rule 4), so
/// one out-of-range `max-age` does not merely lose that directive — it
/// makes the **entire field** fail to parse, and spec §3.2.1 rule 3 then
/// requires a consumer to treat the whole targeted field as absent. A
/// policy meaning "cache this essentially forever" would silently become
/// "this response has no edge caching policy at all".
///
/// So the codec clamps instead. The clamp is chosen to be observably
/// inert: 999,999,999,999,999 seconds is about 31.7 million years, which
/// no cache will outlive and no freshness calculation can distinguish from
/// the larger number the caller asked for. Clamping a value nothing can
/// observe is strictly better than emitting a field nothing can parse.
const MAX_DELTA_SECONDS: u64 = 999_999_999_999_999;

/// Whole seconds of `d`, clamped to [`MAX_DELTA_SECONDS`].
fn delta_seconds(d: Duration) -> u64 {
    d.as_secs().min(MAX_DELTA_SECONDS)
}

/// Build the `Cache-Control` header value for `p` (spec §3.1's emission
/// rules).
///
/// If `p` is `no_store`, this returns `Some("no-store")` and nothing else
/// (rule 1: no other directive may share the header). Otherwise it returns
/// the audience token followed by whichever of `max-age`, `must-revalidate`,
/// `immutable`, `stale-while-revalidate`, and `stale-if-error` apply, in
/// that fixed canonical order (rules 2–8).
///
/// Always returns `Some`: every [`CachePolicy`] carries either `no_store` or
/// an [`Audience`], so there is always at least one directive to emit. The
/// `Option` return type matches the shape of the other emitter functions in
/// this crate, which *can* return `None`.
///
/// Every delta-seconds value is clamped to 999,999,999,999,999 seconds
/// (about 31.7 million years), the largest representable Structured Fields
/// Integer — see spec §3.1's note on representable delta-seconds. A
/// `Duration` larger than that is not a TTL any cache can outlive, but it
/// *is* a value that would make a targeted field unparseable, so the codec
/// emits the boundary rather than an invalid field.
///
/// # Examples
///
/// ```
/// use radis_core::{CachePolicy, seconds};
/// use radis_http::cache_control_value;
///
/// let p = CachePolicy::public().browser_ttl(seconds(30)).must_revalidate();
/// assert_eq!(
///     cache_control_value(&p).as_deref(),
///     Some("public, max-age=30, must-revalidate")
/// );
///
/// assert_eq!(
///     cache_control_value(&CachePolicy::no_store()).as_deref(),
///     Some("no-store")
/// );
/// ```
#[must_use]
pub fn cache_control_value(p: &CachePolicy) -> Option<String> {
    if p.is_no_store() {
        // Spec §3.1 rule 1: emitted alone, no other directive, regardless
        // of anything else set on the policy.
        return Some("no-store".to_string());
    }

    let mut parts = vec![audience_token(p.audience()).to_string()];
    if let Some(ttl) = p.get_browser_ttl() {
        parts.push(format!("max-age={}", delta_seconds(ttl)));
    }
    if p.is_must_revalidate() {
        parts.push("must-revalidate".to_string());
    }
    if p.is_immutable() {
        parts.push("immutable".to_string());
    }
    if let Some(w) = p.get_stale_while_revalidate() {
        parts.push(format!("stale-while-revalidate={}", delta_seconds(w)));
    }
    if let Some(e) = p.get_stale_if_error() {
        parts.push(format!("stale-if-error={}", delta_seconds(e)));
    }
    Some(parts.join(", "))
}

fn audience_token(audience: Audience) -> &'static str {
    match audience {
        Audience::Public => "public",
        Audience::Private => "private",
        // A newer compatible radis-core may introduce an audience this codec
        // cannot implement. Keep it private and suppress shared overrides.
        _ => "private",
    }
}

/// Build the `CDN-Cache-Control` header value for `p`, if spec §3.2 calls
/// for one.
///
/// Returns `None` when:
/// - `p` is `no_store` (rule 1), or
/// - its audience comes from a newer core version and is unknown to this codec, or
/// - no shared TTL is set (rule 2), or
/// - the audience is public and the explicit shared TTL equals the browser
///   TTL (rule 3): ordinary `Cache-Control` already permits shared storage
///   with that lifetime. A private policy still emits an explicit shared
///   override at equality, because the targeted field changes storage
///   permission even when it does not change freshness.
///
/// Otherwise returns `Some(...)`, beginning with `max-age=N` — `N` the
/// shared TTL in whole seconds (rule 4) — including the case where no
/// browser TTL is set at all, and private policies with equal TTLs.
///
/// Per spec §3.2.1, `CDN-Cache-Control` is **self-contained** whenever it is
/// emitted at all: RFC 9213 requires a cache honoring a valid targeted
/// field to ignore `Cache-Control` (and `Expires`) entirely for that
/// response, so `must-revalidate` and any stale-serving windows `p` carries
/// are appended here too — `must-revalidate`, `stale-while-revalidate=N`,
/// then `stale-if-error=N`, mirroring their relative order in
/// [`cache_control_value`] — rather than being left only on `Cache-Control`
/// where a shared cache honoring `CDN-Cache-Control` would never look for
/// them. (Earlier revisions of this profile instead defined a cross-header
/// fallback for a consumer to read those directives from `Cache-Control`;
/// that composition was withdrawn as contrary to RFC 9213's own
/// ignore-the-other-header precedence rule — see spec §3.2.1's Changes
/// entry.)
///
/// # Examples
///
/// ```
/// use radis_core::{CachePolicy, minutes, seconds};
/// use radis_http::cdn_cache_control_value;
///
/// let split = CachePolicy::public().browser_ttl(seconds(30)).shared_ttl(minutes(10));
/// assert_eq!(cdn_cache_control_value(&split).as_deref(), Some("max-age=600"));
///
/// // `fresh_for` sets the ordinary TTL and clears the explicit shared override.
/// let same = CachePolicy::public().fresh_for(seconds(30));
/// assert_eq!(cdn_cache_control_value(&same), None);
///
/// // Self-contained emission: stale windows ride along on CDN-Cache-Control
/// // too, not just Cache-Control, whenever the header is emitted at all.
/// let stale = CachePolicy::public()
///     .browser_ttl(seconds(30))
///     .shared_ttl(minutes(10))
///     .stale_while_revalidate(seconds(300))
///     .stale_if_error(seconds(86_400));
/// assert_eq!(
///     cdn_cache_control_value(&stale).as_deref(),
///     Some("max-age=600, stale-while-revalidate=300, stale-if-error=86400")
/// );
/// ```
#[must_use]
pub fn cdn_cache_control_value(p: &CachePolicy) -> Option<String> {
    if p.is_no_store() || !matches!(p.audience(), Audience::Public | Audience::Private) {
        return None;
    }
    let shared = p.get_shared_ttl()?;
    if let Some(browser) = p.get_browser_ttl() {
        if p.audience() == Audience::Public && browser == shared {
            return None;
        }
    }
    let mut parts = vec![format!("max-age={}", delta_seconds(shared))];
    if p.is_must_revalidate() {
        parts.push("must-revalidate".to_string());
    }
    if let Some(w) = p.get_stale_while_revalidate() {
        parts.push(format!("stale-while-revalidate={}", delta_seconds(w)));
    }
    if let Some(e) = p.get_stale_if_error() {
        parts.push(format!("stale-if-error={}", delta_seconds(e)));
    }
    Some(parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use radis_core::{minutes, seconds};

    #[test]
    fn public_no_ttls() {
        assert_eq!(
            cache_control_value(&CachePolicy::public()).as_deref(),
            Some("public")
        );
    }

    #[test]
    fn private_no_ttls() {
        assert_eq!(
            cache_control_value(&CachePolicy::private()).as_deref(),
            Some("private")
        );
    }

    #[test]
    fn no_store_is_exclusive_and_suppresses_cdn_header() {
        let p = CachePolicy::no_store();
        assert_eq!(cache_control_value(&p).as_deref(), Some("no-store"));
        assert_eq!(cdn_cache_control_value(&p), None);
    }

    #[test]
    fn no_store_suppresses_a_shared_ttl_that_would_otherwise_have_emitted() {
        // The test above cannot fail: a bare `no_store()` policy carries no
        // shared TTL, so `cdn_cache_control_value` returns `None` whether or
        // not §3.2 rule 1's suppression exists. Discriminating it requires a
        // policy that *would* emit the header but for `no-store` — which is
        // the only shape in which the rule does any work.
        let would_emit = CachePolicy::public().shared_ttl(seconds(600));
        assert_eq!(
            cdn_cache_control_value(&would_emit).as_deref(),
            Some("max-age=600"),
            "precondition: this policy must emit, or the test proves nothing"
        );

        let suppressed = CachePolicy::no_store().shared_ttl(seconds(600));
        assert_eq!(cdn_cache_control_value(&suppressed), None);
        assert_eq!(
            cache_control_value(&suppressed).as_deref(),
            Some("no-store")
        );
    }

    #[test]
    fn subsecond_ttls_are_truncated_not_rounded() {
        let policy = CachePolicy::public()
            .browser_ttl(Duration::from_millis(1_999))
            .shared_ttl(Duration::from_millis(2_999));
        assert_eq!(
            cache_control_value(&policy).as_deref(),
            Some("public, max-age=1")
        );
        assert_eq!(
            cdn_cache_control_value(&policy).as_deref(),
            Some("max-age=2")
        );
    }

    #[test]
    fn public_equal_ttls_suppress_the_redundant_cdn_header() {
        let p = CachePolicy::public()
            .browser_ttl(seconds(30))
            .shared_ttl(seconds(30));
        assert_eq!(cdn_cache_control_value(&p), None);
    }

    #[test]
    fn private_equal_ttls_preserve_explicit_shared_storage_permission() {
        let private = CachePolicy::private().browser_ttl(seconds(30));
        assert_eq!(cdn_cache_control_value(&private), None);
        let shared = private.shared_ttl(seconds(30));
        assert_eq!(
            cache_control_value(&shared).as_deref(),
            Some("private, max-age=30")
        );
        assert_eq!(
            cdn_cache_control_value(&shared).as_deref(),
            Some("max-age=30")
        );
        // A single-lifetime policy does not opt private content into shared
        // storage: fresh_for deliberately clears any explicit shared override.
        assert_eq!(
            cdn_cache_control_value(&shared.fresh_for(seconds(30))),
            None
        );
    }

    #[test]
    fn targeted_policy_preserves_must_revalidate_with_and_without_stale_windows() {
        let restricted = CachePolicy::public()
            .browser_ttl(seconds(30))
            .shared_ttl(seconds(600))
            .must_revalidate();
        assert_eq!(
            cdn_cache_control_value(&restricted).as_deref(),
            Some("max-age=600, must-revalidate")
        );
        assert_eq!(
            cdn_cache_control_value(
                &restricted
                    .stale_while_revalidate(seconds(300))
                    .stale_if_error(seconds(3600))
            )
            .as_deref(),
            Some("max-age=600, must-revalidate, stale-while-revalidate=300, stale-if-error=3600")
        );
    }

    #[test]
    fn shared_only_emits_with_no_browser_ttl() {
        let p = CachePolicy::public().shared_ttl(minutes(2));
        assert_eq!(cdn_cache_control_value(&p).as_deref(), Some("max-age=120"));
    }

    #[test]
    fn cdn_header_is_self_contained_with_stale_while_revalidate_only() {
        // Spec §3.2.1: whenever CDN-Cache-Control is emitted, it must carry
        // its own stale-serving directives rather than leaving a shared
        // cache to (wrongly) consult Cache-Control for them.
        let p = CachePolicy::public()
            .browser_ttl(seconds(30))
            .shared_ttl(minutes(10))
            .stale_while_revalidate(seconds(300));
        assert_eq!(
            cdn_cache_control_value(&p).as_deref(),
            Some("max-age=600, stale-while-revalidate=300")
        );
        // Cache-Control still carries it too — self-contained emission adds
        // to CDN-Cache-Control, it does not remove anything from
        // Cache-Control.
        assert_eq!(
            cache_control_value(&p).as_deref(),
            Some("public, max-age=30, stale-while-revalidate=300")
        );
    }

    #[test]
    fn cdn_header_is_self_contained_with_both_stale_directives() {
        let p = CachePolicy::public()
            .browser_ttl(seconds(30))
            .shared_ttl(minutes(10))
            .stale_while_revalidate(seconds(300))
            .stale_if_error(seconds(86_400));
        assert_eq!(
            cdn_cache_control_value(&p).as_deref(),
            Some("max-age=600, stale-while-revalidate=300, stale-if-error=86400")
        );
    }

    #[test]
    fn cdn_header_self_contained_with_stale_if_error_only_no_browser_ttl() {
        // No browser TTL at all (rule 4's "including the case where no
        // browser TTL is set"), shared TTL plus only stale-if-error.
        let p = CachePolicy::public()
            .shared_ttl(seconds(120))
            .stale_if_error(seconds(3600));
        assert_eq!(
            cdn_cache_control_value(&p).as_deref(),
            Some("max-age=120, stale-if-error=3600")
        );
    }

    #[test]
    fn no_split_means_no_cdn_header_even_with_stale_directives_set() {
        // fresh_for (no explicit shared split) must still suppress
        // CDN-Cache-Control entirely — self-containment only applies when
        // the header is emitted at all (rule 3 still governs suppression).
        let p = CachePolicy::public()
            .fresh_for(seconds(30))
            .stale_while_revalidate(seconds(300))
            .stale_if_error(seconds(86_400));
        assert_eq!(cdn_cache_control_value(&p), None);
    }

    #[test]
    fn delta_seconds_are_clamped_to_the_structured_fields_integer_maximum() {
        // HTTP-02: `Duration::as_secs` is a u64, so a caller can express a
        // TTL with sixteen or more digits. Emitting it would make
        // CDN-Cache-Control fail Dictionary parsing outright (spec §3.2.1
        // rule 4), and a consumer would then treat the *whole* targeted
        // field as absent (rule 3) — a policy meaning "cache forever"
        // silently becoming "no edge policy at all".
        let huge = Duration::from_secs(u64::MAX);
        let p = CachePolicy::public()
            .browser_ttl(huge)
            .shared_ttl(Duration::from_secs(u64::MAX - 1))
            .stale_while_revalidate(huge)
            .stale_if_error(huge);

        assert_eq!(
            cache_control_value(&p).as_deref(),
            Some(
                "public, max-age=999999999999999, \
                 stale-while-revalidate=999999999999999, \
                 stale-if-error=999999999999999"
            )
        );
        assert_eq!(
            cdn_cache_control_value(&p).as_deref(),
            Some(
                "max-age=999999999999999, \
                 stale-while-revalidate=999999999999999, \
                 stale-if-error=999999999999999"
            )
        );

        // Every emitted delta-seconds is at most fifteen digits, which is
        // the property that actually matters.
        for value in [
            cache_control_value(&p).unwrap(),
            cdn_cache_control_value(&p).unwrap(),
        ] {
            for directive in value.split(", ") {
                if let Some((_, n)) = directive.split_once('=') {
                    assert!(
                        n.len() <= 15,
                        "{directive:?} exceeds the SF Integer maximum of 15 digits"
                    );
                }
            }
        }
    }

    #[test]
    fn the_clamp_boundary_is_emitted_exactly_and_below_it_is_untouched() {
        let at = CachePolicy::public().browser_ttl(Duration::from_secs(MAX_DELTA_SECONDS));
        assert_eq!(
            cache_control_value(&at).as_deref(),
            Some("public, max-age=999999999999999")
        );
        let below = CachePolicy::public().browser_ttl(Duration::from_secs(MAX_DELTA_SECONDS - 1));
        assert_eq!(
            cache_control_value(&below).as_deref(),
            Some("public, max-age=999999999999998")
        );
    }

    #[test]
    fn a_clamped_shared_ttl_still_suppresses_a_redundant_cdn_header() {
        // Rule 3 compares the *durations*, not the emitted strings, so two
        // different but both-clamped values are still a split and still
        // emit. This pins that the clamp is an emission-time boundary and
        // not a change to the suppression rule.
        let equal = CachePolicy::public()
            .browser_ttl(Duration::from_secs(u64::MAX))
            .shared_ttl(Duration::from_secs(u64::MAX));
        assert_eq!(cdn_cache_control_value(&equal), None);
    }

    #[test]
    fn directive_order_matches_spec_rule_8() {
        let p = CachePolicy::public()
            .browser_ttl(seconds(30))
            .must_revalidate()
            .immutable()
            .stale_while_revalidate(seconds(300))
            .stale_if_error(seconds(604_800));
        assert_eq!(
            cache_control_value(&p).as_deref(),
            Some(
                "public, max-age=30, must-revalidate, immutable, stale-while-revalidate=300, stale-if-error=604800"
            )
        );
    }
}
