//! Freshness and audience policy for a single response.

use std::time::Duration;

/// Who is allowed to store a response.
///
/// This selects RFC 9111's ordinary `public`/`private` `Cache-Control`
/// directive. An explicit [`CachePolicy::shared_ttl`] can separately permit
/// storage by a targeted CDN; see [`CachePolicy::private`] for that boundary.
///
/// Marked `#[non_exhaustive]`: `radis-core` v1 deliberately supports only the
/// two audiences RFC 9111 defines. A future version could plausibly add a
/// finer-grained audience without that being a breaking change for code
/// that already matches on a wildcard arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Audience {
    /// Any cache — the browser, a shared proxy, a CDN edge — may store the
    /// response.
    Public,
    /// Only the requesting user's own browser cache may store the response;
    /// shared caches must not.
    Private,
}

/// Freshness and storage policy for a single response.
///
/// A `CachePolicy` is built starting from exactly one of [`CachePolicy::public`],
/// [`CachePolicy::private`], or [`CachePolicy::no_store`], then refined with
/// value builders — each takes `self` by value and returns `Self`, so calls
/// chain:
///
/// ```
/// use radis_core::{CachePolicy, minutes, seconds};
///
/// let policy = CachePolicy::public()
///     .browser_ttl(seconds(30))
///     .shared_ttl(minutes(10))
///     .stale_while_revalidate(minutes(5));
///
/// assert_eq!(policy.get_browser_ttl(), Some(seconds(30)));
/// assert_eq!(policy.get_shared_ttl(), Some(minutes(10)));
/// ```
///
/// **This type declares freshness intent; it does not itself speak HTTP.**
/// Turning a `CachePolicy` into `Cache-Control` / `CDN-Cache-Control` header
/// values (and back) is the job of the `radis-http` codec crate, which
/// reads a `CachePolicy` purely through its public getters.
///
/// Durations are `std::time::Duration`; HTTP delta-seconds have whole-second
/// resolution, so sub-second precision is truncated at emission time (not by
/// this type, which stores whatever `Duration` it is given).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CachePolicy {
    audience: Audience,
    no_store: bool,
    browser_ttl: Option<Duration>,
    shared_ttl: Option<Duration>,
    stale_while_revalidate: Option<Duration>,
    stale_if_error: Option<Duration>,
    must_revalidate: bool,
    immutable: bool,
}

impl CachePolicy {
    fn base(audience: Audience) -> Self {
        Self {
            audience,
            no_store: false,
            browser_ttl: None,
            shared_ttl: None,
            stale_while_revalidate: None,
            stale_if_error: None,
            must_revalidate: false,
            immutable: false,
        }
    }

    /// Start a policy storable by any cache (`Audience::Public`).
    ///
    /// With no further builders, this emits `Cache-Control: public` and
    /// nothing else — the response is cacheable but has no explicit
    /// freshness lifetime.
    #[must_use]
    pub fn public() -> Self {
        Self::base(Audience::Public)
    }

    /// Start a policy storable only by the end user's own browser
    /// (`Audience::Private`).
    ///
    /// # Warning: `private().shared_ttl(...)` still lets a trusted shared
    /// cache store the response
    ///
    /// `Audience::Private` only controls the `Cache-Control` audience token
    /// (`private` vs. `public`); it does **not** by itself suppress
    /// `CDN-Cache-Control` emission. If you additionally call
    /// [`shared_ttl`](CachePolicy::shared_ttl) on a `private()` policy, the
    /// `radis-http` codec emits both `Cache-Control: private, max-age=...`
    /// *and* `CDN-Cache-Control: max-age=...`. Per RFC 9213, any shared
    /// cache that understands the targeted `CDN-Cache-Control` field
    /// ignores `Cache-Control` entirely for that response and stores it
    /// anyway — despite the `private` token telling ordinary shared caches
    /// not to.
    ///
    /// This is **intentional**: it is how you opt a response into being
    /// cached by *your own* trusted CDN/edge (which understands
    /// `CDN-Cache-Control`) while telling every other, untrusted shared
    /// cache to stay out via the plain `Cache-Control: private` fallback.
    /// It is not a bug and not something `radis-core` will refuse to build.
    ///
    /// But it means `private().shared_ttl(...)` is exactly the combination
    /// that turns **personalized, per-user content into cross-user
    /// exposure** if the trusted edge is in fact a *shared* cache keyed
    /// only by URL: every user who requests that URL while the entry is
    /// fresh receives the first user's stored response body. See
    /// [`shared_ttl`](CachePolicy::shared_ttl) for concrete safe/unsafe
    /// examples of this combination.
    #[must_use]
    pub fn private() -> Self {
        Self::base(Audience::Private)
    }

    /// Start a policy that forbids storage anywhere.
    ///
    /// This emits `Cache-Control: no-store` and nothing else. Per the
    /// contract, a response that must not be stored also has no group
    /// membership: the `radis-http` codec skips `Cache-Groups` emission
    /// for a `no_store` policy regardless of what groups a
    /// [`DeliveryPolicy`](crate::DeliveryPolicy) attaches.
    ///
    /// The reported [`audience`](CachePolicy::audience) of a `no_store`
    /// policy is `Audience::Private` — a conservative default, since
    /// `no_store` forbids storage anywhere and no emitter should ever
    /// consult `audience()` without first checking
    /// [`is_no_store`](CachePolicy::is_no_store).
    #[must_use]
    pub fn no_store() -> Self {
        let mut policy = Self::base(Audience::Private);
        policy.no_store = true;
        policy
    }

    /// Set both the browser and shared freshness lifetime to `d` in one
    /// call.
    ///
    /// This is sugar for the common case where the browser and the edge
    /// should agree on freshness. It sets the browser TTL to `d` and clears
    /// any *explicit* shared TTL previously set via
    /// [`shared_ttl`](CachePolicy::shared_ttl): after `fresh_for`,
    /// [`get_shared_ttl`](CachePolicy::get_shared_ttl) reports `None`, and
    /// the `radis-http` codec emits a single `Cache-Control` header (no
    /// `CDN-Cache-Control`) — the edge simply inherits the browser value.
    ///
    /// Call [`shared_ttl`](CachePolicy::shared_ttl) afterwards to give the
    /// edge a different lifetime than the browser.
    ///
    /// # Examples
    ///
    /// ```
    /// use radis_core::{CachePolicy, seconds};
    ///
    /// let policy = CachePolicy::public().fresh_for(seconds(60));
    /// assert_eq!(policy.get_browser_ttl(), Some(seconds(60)));
    /// assert_eq!(policy.get_shared_ttl(), None);
    /// ```
    #[must_use]
    pub fn fresh_for(mut self, d: Duration) -> Self {
        self.browser_ttl = Some(d);
        self.shared_ttl = None;
        self
    }

    /// Set the browser freshness lifetime (`Cache-Control: max-age`).
    #[must_use]
    pub fn browser_ttl(mut self, d: Duration) -> Self {
        self.browser_ttl = Some(d);
        self
    }

    /// Set an edge-specific freshness lifetime (`CDN-Cache-Control:
    /// max-age`), overriding the browser lifetime for shared caches that
    /// understand RFC 9213.
    ///
    /// # Warning: `shared_ttl` on a `private()` policy still permits shared
    /// storage — this can leak personalized content across users
    ///
    /// For a storable private policy, `shared_ttl` sets the `CDN-Cache-Control`
    /// freshness lifetime. It does **not** check, and cannot know, whether
    /// the response body is safe for a shared cache to hand to a *different*
    /// user than the one who generated it. Combined with
    /// [`CachePolicy::private()`], `shared_ttl` produces a policy that is
    /// **intentionally** still storable by a trusted shared cache (see
    /// [`private`](CachePolicy::private) for why that combination exists).
    ///
    /// If the response body is personalized — a user's name, order history,
    /// account balance, an auth-scoped page, anything that must not be
    /// shown to a second user — calling `shared_ttl` on that response's
    /// policy (whether the policy started `public()` or `private()`) is a
    /// **cross-user information exposure bug**, not a caching optimization.
    /// Such a policy can permit reuse of the first requester's captured
    /// body by other eligible requests for the same cache key. Do not rely
    /// on incidental bypasses to protect personalized content.
    ///
    /// # Examples
    ///
    /// Safe: `public()` shared content — an article page with no per-user
    /// data is exactly what a shared edge cache is for.
    ///
    /// ```
    /// use radis_core::{CachePolicy, seconds};
    ///
    /// let policy = CachePolicy::public()
    ///     .browser_ttl(seconds(30))
    ///     .shared_ttl(seconds(600));
    /// assert_eq!(policy.get_browser_ttl(), Some(seconds(30)));
    /// assert_eq!(policy.get_shared_ttl(), Some(seconds(600)));
    /// ```
    ///
    /// Unsafe: do not do this. A per-user account page must never carry a
    /// `shared_ttl` — it belongs on `no_store` (or `private()` with no
    /// shared TTL at all), never on `private().shared_ttl(...)`, because the
    /// resulting `CDN-Cache-Control` header lets a shared edge return this
    /// exact captured response to the next visitor who requests the same
    /// URL, regardless of who they are:
    ///
    /// ```no_run
    /// use radis_core::{CachePolicy, seconds};
    ///
    /// # fn render_account_page(_user_id: u64) -> String { String::new() }
    /// # let current_user_id = 1;
    /// # let body = render_account_page(current_user_id);
    /// // BUG: `body` is this one user's account balance/order history, but
    /// // `shared_ttl` tells a trusted shared cache it may serve `body` to
    /// // the next visitor of `/account` too.
    /// let unsafe_policy = CachePolicy::private().shared_ttl(seconds(60));
    /// # let _ = unsafe_policy;
    ///
    /// // Correct: personalized content is never shared-cacheable.
    /// let safe_policy = CachePolicy::no_store();
    /// # let _ = safe_policy;
    /// ```
    #[must_use]
    pub fn shared_ttl(mut self, d: Duration) -> Self {
        self.shared_ttl = Some(d);
        self
    }

    /// Allow a shared cache to serve a stale response for `d` after
    /// expiry while it revalidates in the background.
    #[must_use]
    pub fn stale_while_revalidate(mut self, d: Duration) -> Self {
        self.stale_while_revalidate = Some(d);
        self
    }

    /// Allow a shared cache to serve a stale response for `d` if
    /// revalidation fails (for example, the origin is down).
    #[must_use]
    pub fn stale_if_error(mut self, d: Duration) -> Self {
        self.stale_if_error = Some(d);
        self
    }

    /// Require successful validation before reusing a stale response.
    ///
    /// Emitted as `must-revalidate` in ordinary `Cache-Control` and in
    /// `CDN-Cache-Control` whenever an explicit shared policy is emitted.
    /// This restriction takes precedence over stale-serving windows, even
    /// during an origin failure; it does not require validation while fresh.
    ///
    /// # Warning: `must-revalidate` also permits shared reuse of authenticated responses
    ///
    /// RFC 9111 §3.5 (and §5.2.2.2) lets a shared cache store and reuse a
    /// response to a request carrying `Authorization` when the governing
    /// field contains `must-revalidate` (as it does for `public` and
    /// `s-maxage`). With [`shared_ttl`](CachePolicy::shared_ttl) set, the
    /// governing field at an RFC 9213 cache is `CDN-Cache-Control` when
    /// that field is emitted (see [`get_shared_ttl`](Self::get_shared_ttl)), so
    /// `private().shared_ttl(..).must_revalidate()` lets that cache reuse an
    /// authenticated response for other requests to the same URL, which
    /// the same policy without `must_revalidate` does not. Conversely a
    /// `public()` policy whose separate `CDN-Cache-Control` is emitted
    /// without `must_revalidate` carries no authenticated-reuse permission
    /// in that field. Adding `must_revalidate` grants that permission;
    /// omitting the targeted field leaves ordinary `Cache-Control` governing.
    #[must_use]
    pub fn must_revalidate(mut self) -> Self {
        self.must_revalidate = true;
        self
    }

    /// Mark the response body as never changing for the lifetime of its URL
    /// (`Cache-Control: immutable`), letting browsers skip revalidation
    /// entirely until it expires.
    #[must_use]
    pub fn immutable(mut self) -> Self {
        self.immutable = true;
        self
    }

    /// Who may store this response.
    ///
    /// For a policy built via [`no_store`](CachePolicy::no_store), this
    /// reports `Audience::Private` as a conservative default; check
    /// [`is_no_store`](CachePolicy::is_no_store) first.
    #[must_use]
    pub fn audience(&self) -> Audience {
        self.audience
    }

    /// The browser freshness lifetime, if one was set.
    ///
    /// Named with a `get_` prefix (unusual for this crate) because
    /// [`browser_ttl`](CachePolicy::browser_ttl) is already taken by the
    /// value-builder method of the same concept — Rust does not allow two
    /// inherent methods to share a name.
    #[must_use]
    pub fn get_browser_ttl(&self) -> Option<Duration> {
        self.browser_ttl
    }

    /// The edge-specific freshness lifetime, if one was *explicitly* set.
    ///
    /// This is `None` whenever the edge should simply inherit the browser
    /// lifetime — either because no shared lifetime was ever specified, or
    /// because [`fresh_for`](CachePolicy::fresh_for) was called (which sets
    /// the browser lifetime and clears any prior explicit shared lifetime).
    /// It is `Some` only when [`shared_ttl`](CachePolicy::shared_ttl) was
    /// called more recently than any `fresh_for` call. This is what lets
    /// the `radis-http` codec decide whether to emit a `CDN-Cache-Control`
    /// header at all, per the contract: `fresh_for` alone emits a single
    /// `Cache-Control`. An explicit `shared_ttl` permits a separate
    /// `CDN-Cache-Control`, except for `no_store` or a public policy whose
    /// explicit shared and browser lifetimes are equal; those omit it.
    #[must_use]
    pub fn get_shared_ttl(&self) -> Option<Duration> {
        self.shared_ttl
    }

    /// The stale-while-revalidate window, if one was set.
    #[must_use]
    pub fn get_stale_while_revalidate(&self) -> Option<Duration> {
        self.stale_while_revalidate
    }

    /// The stale-if-error window, if one was set.
    #[must_use]
    pub fn get_stale_if_error(&self) -> Option<Duration> {
        self.stale_if_error
    }

    /// Whether this policy forbids storage anywhere
    /// (`Cache-Control: no-store`).
    #[must_use]
    pub fn is_no_store(&self) -> bool {
        self.no_store
    }

    /// Whether this policy requires revalidation once stale
    /// (`Cache-Control: must-revalidate`).
    #[must_use]
    pub fn is_must_revalidate(&self) -> bool {
        self.must_revalidate
    }

    /// Whether this policy marks the response as immutable
    /// (`Cache-Control: immutable`).
    #[must_use]
    pub fn is_immutable(&self) -> bool {
        self.immutable
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{days, hours, minutes, seconds};

    #[test]
    fn public_has_no_ttls_by_default() {
        let p = CachePolicy::public();
        assert_eq!(p.audience(), Audience::Public);
        assert!(!p.is_no_store());
        assert_eq!(p.get_browser_ttl(), None);
        assert_eq!(p.get_shared_ttl(), None);
        assert_eq!(p.get_stale_while_revalidate(), None);
        assert_eq!(p.get_stale_if_error(), None);
        assert!(!p.is_must_revalidate());
        assert!(!p.is_immutable());
    }

    #[test]
    fn private_sets_audience() {
        assert_eq!(CachePolicy::private().audience(), Audience::Private);
    }

    #[test]
    fn no_store_sets_flag_and_conservative_audience() {
        let p = CachePolicy::no_store();
        assert!(p.is_no_store());
        assert_eq!(p.audience(), Audience::Private);
        assert_eq!(p.get_browser_ttl(), None);
    }

    #[test]
    fn fresh_for_sets_browser_and_clears_explicit_shared() {
        let p = CachePolicy::public().fresh_for(seconds(60));
        assert_eq!(p.get_browser_ttl(), Some(seconds(60)));
        assert_eq!(p.get_shared_ttl(), None);
    }

    #[test]
    fn fresh_for_after_explicit_shared_ttl_clears_it() {
        let p = CachePolicy::public()
            .shared_ttl(minutes(10))
            .fresh_for(seconds(60));
        assert_eq!(p.get_browser_ttl(), Some(seconds(60)));
        assert_eq!(
            p.get_shared_ttl(),
            None,
            "fresh_for must clear an explicit shared TTL"
        );
    }

    #[test]
    fn explicit_browser_and_shared_are_independent() {
        let p = CachePolicy::public()
            .browser_ttl(seconds(30))
            .shared_ttl(seconds(600));
        assert_eq!(p.get_browser_ttl(), Some(seconds(30)));
        assert_eq!(p.get_shared_ttl(), Some(seconds(600)));
    }

    #[test]
    fn shared_ttl_after_fresh_for_reintroduces_explicit_override() {
        let p = CachePolicy::public()
            .fresh_for(seconds(60))
            .shared_ttl(minutes(10));
        assert_eq!(p.get_browser_ttl(), Some(seconds(60)));
        assert_eq!(p.get_shared_ttl(), Some(minutes(10)));
    }

    #[test]
    fn stale_while_revalidate_and_stale_if_error() {
        let p = CachePolicy::public()
            .stale_while_revalidate(minutes(5))
            .stale_if_error(hours(1));
        assert_eq!(p.get_stale_while_revalidate(), Some(minutes(5)));
        assert_eq!(p.get_stale_if_error(), Some(hours(1)));
    }

    #[test]
    fn must_revalidate_and_immutable_flags() {
        let p = CachePolicy::public().must_revalidate().immutable();
        assert!(p.is_must_revalidate());
        assert!(p.is_immutable());
    }

    #[test]
    fn builders_are_chainable_and_composable() {
        let p = CachePolicy::public()
            .browser_ttl(seconds(30))
            .shared_ttl(days(1))
            .stale_while_revalidate(minutes(5))
            .stale_if_error(hours(2))
            .must_revalidate()
            .immutable();

        assert_eq!(p.get_browser_ttl(), Some(seconds(30)));
        assert_eq!(p.get_shared_ttl(), Some(days(1)));
        assert_eq!(p.get_stale_while_revalidate(), Some(minutes(5)));
        assert_eq!(p.get_stale_if_error(), Some(hours(2)));
        assert!(p.is_must_revalidate());
        assert!(p.is_immutable());
    }

    #[test]
    fn cache_policy_is_clone_and_partial_eq() {
        let a = CachePolicy::public().browser_ttl(seconds(1));
        let b = a;
        assert_eq!(a, b);
        let c = CachePolicy::public().browser_ttl(seconds(2));
        assert_ne!(a, c);
    }
}
