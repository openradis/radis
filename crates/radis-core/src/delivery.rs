//! Everything an application declares about how one response is delivered.

use crate::{CachePolicy, Group, IntoGroup};

/// Everything an application declares about how one response should be
/// delivered: its freshness policy, the cache groups it belongs to, and any
/// groups its arrival should invalidate.
///
/// Fields are public so callers who prefer struct-update syntax can use it
/// directly; the builder methods exist for the common chained-construction
/// style.
///
/// # Examples
///
/// ```
/// use radis_core::{CachePolicy, DeliveryPolicy, minutes, seconds};
///
/// let policy = DeliveryPolicy::new(
///     CachePolicy::public()
///         .browser_ttl(seconds(30))
///         .shared_ttl(minutes(10)),
/// )
/// .group("article:9281")
/// .group("articles:index");
///
/// assert_eq!(policy.groups.len(), 2);
/// assert!(policy.invalidates.is_empty());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DeliveryPolicy {
    /// The freshness and storage policy for this response.
    pub cache: CachePolicy,
    /// Cache groups this response belongs to (`Cache-Groups`).
    pub groups: Vec<Group>,
    /// Cache groups whose members should be invalidated because of this
    /// response (`Cache-Group-Invalidation`), for example after a mutating
    /// request.
    pub invalidates: Vec<Group>,
}

impl DeliveryPolicy {
    /// Start a policy with the given cache policy and no group
    /// memberships or invalidations.
    #[must_use]
    pub fn new(cache: CachePolicy) -> Self {
        Self {
            cache,
            groups: Vec::new(),
            invalidates: Vec::new(),
        }
    }

    /// Add a cache group this response belongs to.
    ///
    /// `g` may be a [`Group`], `&Group`, `&str`, `String`, or any
    /// application type implementing [`IntoGroup`]. See [`IntoGroup`] for
    /// the panic behavior of the string conversions.
    #[must_use]
    pub fn group(mut self, g: impl IntoGroup) -> Self {
        self.groups.push(g.into_group());
        self
    }

    /// Add a cache group that should be invalidated because of this
    /// response.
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
    /// `g` may be a [`Group`], `&Group`, `&str`, `String`, or any
    /// application type implementing [`IntoGroup`]. See [`IntoGroup`] for
    /// the panic behavior of the string conversions.
    #[must_use]
    pub fn invalidates(mut self, g: impl IntoGroup) -> Self {
        self.invalidates.push(g.into_group());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seconds;

    #[test]
    fn new_starts_empty() {
        let p = DeliveryPolicy::new(CachePolicy::public());
        assert!(p.groups.is_empty());
        assert!(p.invalidates.is_empty());
    }

    #[test]
    fn group_appends_in_order() {
        let p = DeliveryPolicy::new(CachePolicy::public())
            .group("a")
            .group("b");
        assert_eq!(
            p.groups,
            vec![Group::new("a").unwrap(), Group::new("b").unwrap()]
        );
    }

    #[test]
    fn invalidates_appends_in_order() {
        let p = DeliveryPolicy::new(CachePolicy::public())
            .invalidates("a")
            .invalidates("b");
        assert_eq!(
            p.invalidates,
            vec![Group::new("a").unwrap(), Group::new("b").unwrap()]
        );
    }

    #[test]
    fn accepts_group_and_ref_group_and_strings() {
        let g = Group::new("owned").unwrap();
        let p = DeliveryPolicy::new(CachePolicy::public())
            .group(g.clone())
            .group(&g)
            .group("literal")
            .group(String::from("owned-string"));
        assert_eq!(p.groups.len(), 4);
    }

    #[test]
    fn cache_field_is_preserved() {
        let p = DeliveryPolicy::new(CachePolicy::public().browser_ttl(seconds(30)));
        assert_eq!(p.cache.get_browser_ttl(), Some(seconds(30)));
    }

    #[test]
    fn struct_update_syntax_works_since_fields_are_public() {
        let base = DeliveryPolicy::new(CachePolicy::public());
        let updated = DeliveryPolicy {
            groups: vec![Group::new("x").unwrap()],
            ..base
        };
        assert_eq!(updated.groups.len(), 1);
    }
}
