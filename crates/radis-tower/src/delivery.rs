//! [`Delivery`]: a small ergonomic wrapper around a response body.

use radis_core::{CachePolicy, DeliveryPolicy, IntoGroup};

/// A response body paired with an (optional) [`DeliveryPolicy`] declaration.
///
/// `Delivery<T>` is sugar over the extension-based mechanism described in the
/// crate docs, not the mechanism itself: `Delivery::new(body).cache(policy)`
/// builds up a [`DeliveryPolicy`] the same way `DeliveryPolicy::new(policy)`
/// would, and — under the `axum` feature — its [`IntoResponse`] impl inserts
/// that policy into [`Response::extensions_mut`] exactly like inserting it by
/// hand. Nothing about `Delivery` is required; handlers that would rather
/// build a plain response and call `res.extensions_mut().insert(policy)`
/// themselves get identical behavior from [`RadisLayer`](crate::RadisLayer).
///
/// # Without the layer, no headers
///
/// `Delivery`'s `IntoResponse` impl *only* attaches the extension — it never
/// writes headers itself (see the crate docs for why: emission is the
/// layer's job, so it happens exactly once). A handler returning
/// `Delivery<T>` from a router that is not wrapped in [`RadisLayer`](crate::RadisLayer) will
/// serve `T`'s normal response with a `DeliveryPolicy` sitting unused in its
/// extensions — no `Cache-Control`, no `Cache-Groups`, nothing on the wire.
/// Always pair `Delivery<T>` with a [`RadisLayer`](crate::RadisLayer)
/// somewhere in the service stack.
///
/// [`IntoResponse`]: https://docs.rs/axum-core/latest/axum_core/response/trait.IntoResponse.html
/// [`Response::extensions_mut`]: http::Response::extensions_mut
#[derive(Debug, Clone)]
pub struct Delivery<T> {
    body: T,
    policy: Option<DeliveryPolicy>,
}

impl<T> Delivery<T> {
    /// Wrap `body` with no delivery policy declared yet.
    ///
    /// Until `.cache()`, `.group()`, `.invalidates()`, or `.policy()` is
    /// called, this `Delivery` carries no [`DeliveryPolicy`] at all: under
    /// the `axum` feature, converting it to a response inserts no extension,
    /// and RADIS emits no headers for it.
    ///
    /// # Examples
    ///
    /// ```
    /// use radis_tower::Delivery;
    ///
    /// let delivery = Delivery::new("hello");
    /// assert!(delivery.policy_ref().is_none());
    /// ```
    #[must_use]
    pub fn new(body: T) -> Self {
        Self { body, policy: None }
    }

    /// Set (or replace) this response's [`CachePolicy`].
    ///
    /// # Examples
    ///
    /// ```
    /// use radis_core::{CachePolicy, seconds};
    /// use radis_tower::Delivery;
    ///
    /// let delivery = Delivery::new("hello").cache(CachePolicy::public().browser_ttl(seconds(30)));
    /// assert_eq!(
    ///     delivery.policy_ref().unwrap().cache.get_browser_ttl(),
    ///     Some(seconds(30))
    /// );
    /// ```
    #[must_use]
    pub fn cache(mut self, cache: CachePolicy) -> Self {
        match self.policy.as_mut() {
            Some(policy) => policy.cache = cache,
            None => self.policy = Some(DeliveryPolicy::new(cache)),
        }
        self
    }

    /// Add a cache group this response belongs to.
    ///
    /// If no [`CachePolicy`] has been set yet (no prior `.cache()` or
    /// `.policy()` call), one defaults to [`CachePolicy::private`] — a
    /// conservative choice so a group declaration never accidentally makes a
    /// response shared-cacheable. Call `.cache()` first for explicit control.
    ///
    /// # Examples
    ///
    /// ```
    /// use radis_tower::Delivery;
    ///
    /// struct ArticleId(u64);
    /// impl radis_core::IntoGroup for ArticleId {
    ///     fn into_group(self) -> radis_core::Group {
    ///         radis_core::Group::new(format!("article:{}", self.0)).unwrap()
    ///     }
    /// }
    ///
    /// let delivery = Delivery::new("hello").group(ArticleId(9281));
    /// assert_eq!(delivery.policy_ref().unwrap().groups.len(), 1);
    /// ```
    #[must_use]
    pub fn group(mut self, g: impl IntoGroup) -> Self {
        self.policy_mut().groups.push(g.into_group());
        self
    }

    /// Add a cache group that this response's arrival should invalidate.
    ///
    /// Piggyback invalidation applies only to responses to unsafe request
    /// methods, such as `POST`. A conformant consumer ignores this field on
    /// safe-method responses (including `GET` and `HEAD`), regardless of the
    /// status. For an unsafe method, even an error response can invalidate:
    /// response status does not cancel the signal. This builder declares a
    /// policy; it does not change the request method or make mutations via
    /// `GET` appropriate. Use the out-of-band binding when the mutation does
    /// not traverse the consumer.
    ///
    /// Like [`group`](Delivery::group), this defaults to
    /// [`CachePolicy::private`] if no cache policy has been set yet.
    ///
    /// # Examples
    ///
    /// ```
    /// use radis_core::CachePolicy;
    /// use radis_tower::Delivery;
    ///
    /// let delivery = Delivery::new(())
    ///     .cache(CachePolicy::no_store())
    ///     .invalidates("article:9281");
    /// assert_eq!(delivery.policy_ref().unwrap().invalidates.len(), 1);
    /// ```
    #[must_use]
    pub fn invalidates(mut self, g: impl IntoGroup) -> Self {
        self.policy_mut().invalidates.push(g.into_group());
        self
    }

    /// Replace the entire delivery policy in one call, discarding anything
    /// set by prior `.cache()`/`.group()`/`.invalidates()` calls.
    ///
    /// # Examples
    ///
    /// ```
    /// use radis_core::{CachePolicy, DeliveryPolicy};
    /// use radis_tower::Delivery;
    ///
    /// let policy = DeliveryPolicy::new(CachePolicy::public()).group("a");
    /// let delivery = Delivery::new(()).group("discarded").policy(policy.clone());
    /// assert_eq!(delivery.policy_ref(), Some(&policy));
    /// ```
    #[must_use]
    pub fn policy(mut self, policy: DeliveryPolicy) -> Self {
        self.policy = Some(policy);
        self
    }

    /// The declared policy, if any.
    ///
    /// # Examples
    ///
    /// ```
    /// use radis_tower::Delivery;
    ///
    /// assert!(Delivery::new("hi").policy_ref().is_none());
    /// ```
    #[must_use]
    pub fn policy_ref(&self) -> Option<&DeliveryPolicy> {
        self.policy.as_ref()
    }

    /// Consume this `Delivery`, discarding any declared policy and returning
    /// just the wrapped body.
    #[must_use]
    pub fn into_inner(self) -> T {
        self.body
    }

    fn policy_mut(&mut self) -> &mut DeliveryPolicy {
        self.policy
            .get_or_insert_with(|| DeliveryPolicy::new(CachePolicy::private()))
    }
}

#[cfg(feature = "axum")]
impl<T> axum_core::response::IntoResponse for Delivery<T>
where
    T: axum_core::response::IntoResponse,
{
    /// Delegate to `T::into_response`, then — if a policy was declared —
    /// insert it into [`Response::extensions_mut`](http::Response::extensions_mut).
    ///
    /// This never writes headers itself; see the type-level docs on why that
    /// is [`RadisLayer`](crate::RadisLayer)'s job, and what happens if one
    /// isn't in the service stack.
    fn into_response(self) -> axum_core::response::Response {
        let mut res = self.body.into_response();
        if let Some(policy) = self.policy {
            res.extensions_mut().insert(policy);
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use radis_core::seconds;

    #[test]
    fn new_has_no_policy() {
        let d = Delivery::new(42);
        assert!(d.policy_ref().is_none());
    }

    #[test]
    fn cache_creates_policy_on_first_call() {
        let d = Delivery::new(()).cache(CachePolicy::public().browser_ttl(seconds(5)));
        assert_eq!(
            d.policy_ref().unwrap().cache.get_browser_ttl(),
            Some(seconds(5))
        );
    }

    #[test]
    fn cache_replaces_existing_cache_policy() {
        let d = Delivery::new(())
            .cache(CachePolicy::public().browser_ttl(seconds(5)))
            .cache(CachePolicy::private());
        let policy = d.policy_ref().unwrap();
        assert_eq!(policy.cache.audience(), radis_core::Audience::Private);
        assert_eq!(policy.cache.get_browser_ttl(), None);
    }

    #[test]
    fn group_defaults_to_private_cache_policy_when_unset() {
        let d = Delivery::new(()).group("a");
        let policy = d.policy_ref().unwrap();
        assert_eq!(policy.cache.audience(), radis_core::Audience::Private);
        assert_eq!(policy.groups.len(), 1);
    }

    #[test]
    fn group_and_invalidates_append_in_order() {
        let d = Delivery::new(())
            .cache(CachePolicy::public())
            .group("a")
            .group("b")
            .invalidates("c");
        let policy = d.policy_ref().unwrap();
        assert_eq!(policy.groups.len(), 2);
        assert_eq!(policy.invalidates.len(), 1);
    }

    #[test]
    fn policy_replaces_everything() {
        let full = DeliveryPolicy::new(CachePolicy::public()).group("kept");
        let d = Delivery::new(())
            .cache(CachePolicy::no_store())
            .group("discarded")
            .policy(full.clone());
        assert_eq!(d.policy_ref(), Some(&full));
    }

    #[test]
    fn into_inner_returns_body() {
        let d = Delivery::new("body").cache(CachePolicy::public());
        assert_eq!(d.into_inner(), "body");
    }
}

#[cfg(all(test, feature = "axum"))]
mod axum_tests {
    use super::*;
    use axum_core::response::IntoResponse;
    use radis_core::seconds;

    #[test]
    fn into_response_inserts_extension_when_policy_declared() {
        let delivery = Delivery::new("hi").cache(CachePolicy::public().browser_ttl(seconds(30)));
        let res = delivery.into_response();
        let policy = res
            .extensions()
            .get::<DeliveryPolicy>()
            .expect("policy extension must be present");
        assert_eq!(policy.cache.get_browser_ttl(), Some(seconds(30)));
    }

    #[test]
    fn into_response_inserts_no_extension_when_no_policy_declared() {
        let res = Delivery::new("hi").into_response();
        assert!(res.extensions().get::<DeliveryPolicy>().is_none());
    }
}
