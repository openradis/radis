//! Out-of-band invalidation events (producer side).

use crate::{Group, IntoGroup};

/// An out-of-band invalidation event, from the producer's side.
///
/// A [`DeliveryPolicy`](crate::DeliveryPolicy)'s `invalidates` field piggybacks
/// invalidation onto a response that already traverses the cache (per RFC
/// 9875). `Invalidation` is the same idea carried out of band, for the case
/// where nothing convenient traverses the cache — for example, a background
/// job that regenerates an article should be able to invalidate its group
/// without synthesizing an HTTP response. `radis-http` encodes the field
/// values of the invalidation request the spec defines (profile §5); sending
/// and authenticating that request is the caller's job. This crate only
/// models the payload.
///
/// The field is public so callers can also construct it directly with
/// struct syntax.
///
/// # Examples
///
/// ```
/// use radis_core::Invalidation;
///
/// let event = Invalidation::new().group("article:9281");
/// assert_eq!(event.groups.len(), 1);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Invalidation {
    /// The groups to invalidate.
    pub groups: Vec<Group>,
}

impl Invalidation {
    /// Start an invalidation event with no groups.
    #[must_use]
    pub fn new() -> Self {
        Self { groups: Vec::new() }
    }

    /// Add a group to invalidate.
    ///
    /// `g` may be a [`Group`], `&Group`, `&str`, `String`, or any
    /// application type implementing [`IntoGroup`]. See [`IntoGroup`] for
    /// the panic behavior of the string conversions.
    #[must_use]
    pub fn group(mut self, g: impl IntoGroup) -> Self {
        self.groups.push(g.into_group());
        self
    }
}

impl Default for Invalidation {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_starts_empty() {
        assert!(Invalidation::new().groups.is_empty());
    }

    #[test]
    fn default_matches_new() {
        assert_eq!(Invalidation::default(), Invalidation::new());
    }

    #[test]
    fn group_appends_in_order() {
        let event = Invalidation::new().group("a").group("b");
        assert_eq!(
            event.groups,
            vec![Group::new("a").unwrap(), Group::new("b").unwrap()]
        );
    }

    #[test]
    fn struct_syntax_works_since_field_is_public() {
        let event = Invalidation {
            groups: vec![Group::new("x").unwrap()],
        };
        assert_eq!(event.groups.len(), 1);
    }
}
