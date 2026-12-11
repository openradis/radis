//! The RADIS contract: typed, portable HTTP delivery semantics.
//!
//! `radis-core` is the vocabulary an application uses to declare how one of its
//! HTTP responses may be **cached, grouped, and invalidated** —
//! [`CachePolicy`], [`Group`], [`DeliveryPolicy`], [`Invalidation`] — without
//! saying anything about HTTP itself. Turning that vocabulary into headers
//! (and back) is the job of the `radis-http` codec crate; wiring it into a
//! framework is the job of `radis-tower`. This crate has no I/O, no async,
//! and zero non-`std` dependencies.
//!
//! # Typed construction, not typed caching
//!
//! [`Group`] validates and centralizes how you *build* a group name; it does
//! not — cannot — make caching itself type-safe. On the wire a group is
//! nothing but an opaque string (RFC 9875's `Cache-Groups` and
//! `Cache-Group-Invalidation`). Two `Group`s with the same text are
//! indistinguishable to any cache, regardless of which Rust type produced
//! them. Prefer implementing [`IntoGroup`] for your own identifiers (an
//! `ArticleId`, an `AccountId`) over hand-writing group strings at every call
//! site — that buys you a single place where the naming convention lives and
//! typos become compile errors, not caching correctness beyond what the
//! string itself expresses.
//!
//! # Example
//!
//! ```
//! use radis_core::{CachePolicy, DeliveryPolicy, minutes, seconds};
//!
//! struct ArticleId(u64);
//!
//! impl radis_core::IntoGroup for ArticleId {
//!     fn into_group(self) -> radis_core::Group {
//!         radis_core::Group::new(format!("article:{}", self.0)).expect("well-formed group")
//!     }
//! }
//!
//! let policy = DeliveryPolicy::new(
//!     CachePolicy::public()
//!         .browser_ttl(seconds(30))
//!         .shared_ttl(minutes(10))
//!         .stale_while_revalidate(minutes(5)),
//! )
//! .group(ArticleId(9281))
//! .group("articles:index");
//!
//! assert_eq!(policy.groups.len(), 2);
//! assert_eq!(policy.cache.get_browser_ttl(), Some(seconds(30)));
//! ```
//!
//! On the wire, that is nothing but standard HTTP:
//!
//! ```http
//! Cache-Control: public, max-age=30, stale-while-revalidate=300
//! CDN-Cache-Control: max-age=600, stale-while-revalidate=300
//! Cache-Groups: "article:9281", "articles:index"
//! ```

#![deny(missing_docs)]
#![forbid(unsafe_code)]

mod cache;
mod delivery;
mod group;
mod invalidation;

pub use cache::{Audience, CachePolicy};
pub use delivery::DeliveryPolicy;
pub use group::{Group, GroupError, IntoGroup};
pub use invalidation::Invalidation;

use std::time::Duration;

/// `n` whole seconds, as a [`Duration`].
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// assert_eq!(radis_core::seconds(30), Duration::from_secs(30));
/// ```
#[must_use]
pub fn seconds(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// `n` whole minutes, as a [`Duration`].
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// assert_eq!(radis_core::minutes(2), Duration::from_secs(120));
/// ```
#[must_use]
pub fn minutes(n: u64) -> Duration {
    Duration::from_secs(n).saturating_mul(60)
}

/// `n` whole hours, as a [`Duration`].
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// assert_eq!(radis_core::hours(1), Duration::from_secs(3_600));
/// ```
#[must_use]
pub fn hours(n: u64) -> Duration {
    Duration::from_secs(n).saturating_mul(3_600)
}

/// `n` whole days, as a [`Duration`].
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// assert_eq!(radis_core::days(1), Duration::from_secs(86_400));
/// ```
#[must_use]
pub fn days(n: u64) -> Duration {
    Duration::from_secs(n).saturating_mul(86_400)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_is_identity() {
        assert_eq!(seconds(45), Duration::from_secs(45));
    }

    #[test]
    fn minutes_multiplies_by_sixty() {
        assert_eq!(minutes(3), Duration::from_secs(180));
        assert_eq!(minutes(0), Duration::ZERO);
    }

    #[test]
    fn hours_multiplies_by_thirty_six_hundred() {
        assert_eq!(hours(2), Duration::from_secs(7_200));
    }

    #[test]
    fn days_multiplies_by_eighty_six_thousand_four_hundred() {
        assert_eq!(days(7), Duration::from_secs(604_800));
    }

    #[test]
    fn helpers_saturate_instead_of_panicking_on_overflow() {
        // u64::MAX seconds, scaled up, would overflow a naive `n * 86_400`
        // computation; `saturating_mul` clamps to `Duration::MAX` instead of
        // panicking.
        assert_eq!(days(u64::MAX), Duration::MAX);
    }
}
