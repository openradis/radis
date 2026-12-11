//! The application's cache groups, as types.
//!
//! Every group name this example ever emits — on a `Cache-Groups` response
//! header, into the outbox, or onto the wire as
//! `Cache-Group-Invalidation` — is built here. There is no `format!("article:{id}")`
//! anywhere else in the crate, which is the entire benefit
//! [`IntoGroup`] buys: one place where the naming convention lives, and a
//! typo becomes a compile error instead of a cache that silently never
//! invalidates.
//!
//! It buys nothing beyond that. On the wire a group is an opaque string
//! (RFC 9875); `ArticleId(7).into_group()` and the literal `"article:7"` are
//! indistinguishable to any cache. Typed construction, not typed caching —
//! `radis_core`'s own module docs say so, and this example does not claim
//! otherwise.

use radis_core::{Group, IntoGroup};

/// One article's group: `article:<id>`.
///
/// Responses that render article `id` declare membership in it; a mutation
/// of article `id` declares invalidation of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArticleId(pub i64);

impl IntoGroup for ArticleId {
    fn into_group(self) -> Group {
        // `article:<i64>` is ASCII, well inside `Group::MAX_LEN`, and
        // contains no character `Group` rejects, so this cannot fail.
        Group::new(format!("article:{}", self.0)).expect("well-formed group")
    }
}

/// The group every article-list-shaped response belongs to:
/// `articles:index`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArticleIndex;

impl IntoGroup for ArticleIndex {
    fn into_group(self) -> Group {
        Group::new("articles:index").expect("well-formed group")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn article_group_is_the_documented_shape() {
        assert_eq!(ArticleId(7).into_group().as_str(), "article:7");
    }

    #[test]
    fn index_group_is_the_documented_shape() {
        assert_eq!(ArticleIndex.into_group().as_str(), "articles:index");
    }

    #[test]
    fn a_typed_group_is_indistinguishable_from_the_string() {
        // The point of the "typed construction, not typed caching" caveat,
        // asserted rather than only asserted in prose.
        assert_eq!(
            ArticleId(9281).into_group(),
            Group::new("article:9281").unwrap()
        );
    }
}
