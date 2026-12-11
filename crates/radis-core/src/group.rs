//! Opaque, validated cache-group identifiers.

use std::error::Error;
use std::fmt;
use std::str::FromStr;

/// An opaque, validated identifier for a cache group.
///
/// Groups are how an application tells the edge "these responses are related";
/// invalidating a group purges every cached response that carries it. On the
/// wire a group is nothing but a string (see RFC 9875's `Cache-Groups` and
/// `Cache-Group-Invalidation`), typically composed like `article:9281` or
/// `articles:index`.
///
/// **This type is type-safe *construction*, not type-safe *caching*.** A
/// `Group` guarantees the string you send is well-formed; it does not know
/// what `article:9281` *means*, cannot prevent two unrelated parts of an
/// application from colliding on the same spelling, and disappears entirely
/// on the wire — the edge only ever sees an opaque string. Prefer wrapping
/// your own identifiers in an application type that implements [`IntoGroup`]
/// rather than building group strings by hand.
///
/// A candidate string is valid as a `Group` when it is:
///
/// - **non-empty**,
/// - **printable US-ASCII only**: every byte is in `0x20..=0x7E`. This is
///   not an arbitrary restriction — RFC 9651 `sf-string`s (the wire format
///   for `Cache-Groups` and `Cache-Group-Invalidation`, per delivery-profile
///   §3.3.3) can only carry bytes in that range, so anything outside it
///   (control characters, or non-ASCII UTF-8 such as accented letters or
///   emoji) cannot be losslessly represented on the wire and is rejected at
///   construction time rather than failing later at emission. `"` (`0x22`)
///   and `\` (`0x5C`) *are* allowed here — they are within the printable
///   range and the `radis-http` codec is responsible for escaping them
///   when it serializes the sf-string, and
/// - at most [`Group::MAX_LEN`] bytes long (RFC 9875's compliance floor is 32
///   characters per group; `radis-core` is stricter by default to leave
///   headroom under real-world header size limits).
///
/// # Examples
///
/// ```
/// use radis_core::Group;
///
/// let group = Group::new("article:9281").unwrap();
/// assert_eq!(group.as_str(), "article:9281");
///
/// assert!(Group::new("").is_err(), "empty group names are rejected");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Group(String);

impl Group {
    /// The maximum length of a group name, in bytes.
    pub const MAX_LEN: usize = 256;

    /// Validate `s` and construct a `Group`, or describe why it is invalid.
    ///
    /// This is the fallible constructor. For call sites that would rather
    /// panic on invalid input (for example, a literal group name known at
    /// compile time), see [`IntoGroup`]'s `&str`/`String` implementations.
    ///
    /// # Errors
    ///
    /// Returns [`GroupError`] if `s` is empty, contains a byte outside the
    /// printable ASCII range `0x20..=0x7E` (which includes all control
    /// characters and all non-ASCII UTF-8), or exceeds [`Group::MAX_LEN`]
    /// bytes.
    ///
    /// # Examples
    ///
    /// ```
    /// use radis_core::{Group, GroupError};
    ///
    /// assert!(Group::new("article:9281").is_ok());
    /// assert_eq!(Group::new(""), Err(GroupError::Empty));
    /// ```
    pub fn new(s: impl Into<String>) -> Result<Self, GroupError> {
        let s = s.into();
        if s.is_empty() {
            return Err(GroupError::Empty);
        }
        if let Some(byte_index) = s.bytes().position(|b| !(0x20..=0x7E).contains(&b)) {
            return Err(GroupError::NotPrintableAscii { byte_index });
        }
        if s.len() > Self::MAX_LEN {
            return Err(GroupError::TooLong { len: s.len() });
        }
        Ok(Self(s))
    }

    /// Borrow the group name as a string slice.
    ///
    /// This is the value that appears on the wire (inside an sf-string, per
    /// RFC 9651) — there is no other representation.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Group {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for Group {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl TryFrom<&str> for Group {
    type Error = GroupError;

    fn try_from(s: &str) -> Result<Self, Self::Error> {
        Self::new(s)
    }
}

impl TryFrom<String> for Group {
    type Error = GroupError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::new(s)
    }
}

impl FromStr for Group {
    type Err = GroupError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

/// Why a candidate string failed [`Group`] validation.
///
/// Marked `#[non_exhaustive]`: future versions may add further validation
/// rules (for example, discouraging leading/trailing whitespace) without
/// that being a breaking change for code that only matches the variants it
/// cares about and otherwise falls through a wildcard arm.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GroupError {
    /// The candidate string was empty. Groups must be non-empty.
    Empty,
    /// The candidate string contains a byte outside the printable ASCII
    /// range `0x20..=0x7E` — a control character, or non-ASCII UTF-8 (for
    /// example an accented letter or emoji). RFC 9651 `sf-string`s, the wire
    /// format for group names, cannot represent anything outside that
    /// range.
    NotPrintableAscii {
        /// Byte offset of the first disallowed byte. For a multi-byte UTF-8
        /// character, this is the offset of its first byte.
        byte_index: usize,
    },
    /// The candidate string exceeds [`Group::MAX_LEN`] bytes.
    TooLong {
        /// Length of the candidate string, in bytes.
        len: usize,
    },
}

impl fmt::Display for GroupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "group name must not be empty"),
            Self::NotPrintableAscii { byte_index } => write!(
                f,
                "group name must be printable ASCII (0x20-0x7E); found a disallowed byte at offset {byte_index}"
            ),
            Self::TooLong { len } => write!(
                f,
                "group name exceeds the {max}-byte limit (was {len} bytes)",
                max = Group::MAX_LEN
            ),
        }
    }
}

impl Error for GroupError {}

/// Conversion into a validated [`Group`].
///
/// This is how [`DeliveryPolicy::group`](crate::DeliveryPolicy::group) and
/// [`DeliveryPolicy::invalidates`](crate::DeliveryPolicy::invalidates)
/// accept anything group-shaped. Implement it for your own application
/// identifiers (an `ArticleId`, an `AccountId`, ...) so call sites read
/// naturally and typos in hand-written group strings become impossible:
///
/// ```
/// use radis_core::{Group, IntoGroup};
///
/// struct ArticleId(u64);
///
/// impl IntoGroup for ArticleId {
///     fn into_group(self) -> Group {
///         // Formatted group names built from known-valid inputs (like a
///         // `u64`) cannot fail validation, so this is safe to unwrap.
///         Group::new(format!("article:{}", self.0)).expect("well-formed group")
///     }
/// }
///
/// assert_eq!(ArticleId(9281).into_group().as_str(), "article:9281");
/// ```
///
/// `&str` and `String` also implement `IntoGroup` for convenience, but do so
/// by **panicking** on invalid input — reach for [`Group::new`] instead at
/// any call site where the input is not a trusted literal.
pub trait IntoGroup {
    /// Convert `self` into a validated [`Group`].
    fn into_group(self) -> Group;
}

impl IntoGroup for Group {
    fn into_group(self) -> Group {
        self
    }
}

impl IntoGroup for &Group {
    fn into_group(self) -> Group {
        self.clone()
    }
}

impl IntoGroup for &str {
    /// # Panics
    ///
    /// Panics if `self` fails [`Group`] validation. The panic message
    /// states the offending rule (via [`GroupError`]'s `Display`). Prefer
    /// [`Group::new`] when the input is not a trusted literal.
    fn into_group(self) -> Group {
        Group::new(self).unwrap_or_else(|e| panic!("RADIS: invalid group name: {e}"))
    }
}

impl IntoGroup for String {
    /// # Panics
    ///
    /// Panics if `self` fails [`Group`] validation. The panic message
    /// states the offending rule (via [`GroupError`]'s `Display`). Prefer
    /// [`Group::new`] when the input is not a trusted literal.
    fn into_group(self) -> Group {
        Group::new(self).unwrap_or_else(|e| panic!("RADIS: invalid group name: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_simple_ascii() {
        let g = Group::new("article:9281").unwrap();
        assert_eq!(g.as_str(), "article:9281");
    }

    #[test]
    fn rejects_non_ascii_unicode() {
        // Non-ASCII UTF-8 cannot be represented in an RFC 9651 sf-string,
        // so it is rejected, not passed through. The first offending byte
        // is the leading byte of `é`'s 2-byte UTF-8 encoding, at offset 3.
        let err = Group::new("café:9281").unwrap_err();
        assert_eq!(err, GroupError::NotPrintableAscii { byte_index: 3 });
    }

    #[test]
    fn rejects_empty() {
        assert_eq!(Group::new(""), Err(GroupError::Empty));
    }

    #[test]
    fn rejects_control_characters() {
        let err = Group::new("article\t9281").unwrap_err();
        assert_eq!(err, GroupError::NotPrintableAscii { byte_index: 7 });

        let err = Group::new("bad\nname").unwrap_err();
        assert_eq!(err, GroupError::NotPrintableAscii { byte_index: 3 });

        // NUL and DEL are control characters too.
        assert!(matches!(
            Group::new("a\0b"),
            Err(GroupError::NotPrintableAscii { byte_index: 1 })
        ));
        assert!(matches!(
            Group::new("a\u{7f}b"),
            Err(GroupError::NotPrintableAscii { byte_index: 1 })
        ));
    }

    #[test]
    fn rejects_boundary_below_printable_range_0x1f() {
        // 0x1F (unit separator) is the byte immediately below the printable
        // range and must be rejected.
        let err = Group::new("a\u{1f}b").unwrap_err();
        assert_eq!(err, GroupError::NotPrintableAscii { byte_index: 1 });
    }

    #[test]
    fn accepts_boundary_space_0x20() {
        // 0x20 (space) is the lowest byte in the printable range.
        assert!(Group::new("a b").is_ok());
    }

    #[test]
    fn accepts_boundary_tilde_0x7e() {
        // 0x7E (`~`) is the highest byte in the printable range.
        assert!(Group::new("a~b").is_ok());
    }

    #[test]
    fn rejects_boundary_above_printable_range_0x7f() {
        // 0x7F (DEL) is the byte immediately above the printable range and
        // must be rejected.
        let err = Group::new("a\u{7f}b").unwrap_err();
        assert_eq!(err, GroupError::NotPrintableAscii { byte_index: 1 });
    }

    #[test]
    fn accepts_dquote_and_backslash() {
        // The sf-string delimiter and escape character are themselves
        // within the printable range and remain allowed here — escaping
        // them is the codec's job at emission time, not a construction-time
        // rejection.
        let g = Group::new(r#"a"b\c"#).unwrap();
        assert_eq!(g.as_str(), "a\"b\\c");
    }

    #[test]
    fn rejects_multibyte_utf8_with_byte_index_of_leading_byte() {
        // A multi-byte UTF-8 character (here, the 3-byte snowman ☃) is
        // rejected at the offset of its first byte, which is also its
        // character boundary.
        let err = Group::new("a☃b").unwrap_err();
        assert_eq!(err, GroupError::NotPrintableAscii { byte_index: 1 });
    }

    #[test]
    fn accepts_exactly_256_bytes() {
        let s = "a".repeat(Group::MAX_LEN);
        assert_eq!(s.len(), 256);
        assert!(Group::new(s).is_ok());
    }

    #[test]
    fn rejects_257_bytes() {
        let s = "a".repeat(Group::MAX_LEN + 1);
        assert_eq!(Group::new(s), Err(GroupError::TooLong { len: 257 }));
    }

    #[test]
    fn empty_takes_precedence_and_length_checked_last() {
        // Sanity check on validation order: empty short-circuits before any
        // other rule could apply.
        assert_eq!(Group::new(""), Err(GroupError::Empty));
    }

    #[test]
    fn as_str_and_display_agree() {
        let g = Group::new("x").unwrap();
        assert_eq!(g.as_str(), g.to_string());
    }

    #[test]
    fn ordering_is_stable_and_lexicographic() {
        let mut groups = [
            Group::new("b").unwrap(),
            Group::new("a").unwrap(),
            Group::new("c").unwrap(),
        ];
        groups.sort();
        let names: Vec<&str> = groups.iter().map(Group::as_str).collect();
        assert_eq!(names, ["a", "b", "c"]);
    }

    #[test]
    fn try_from_str_and_string() {
        let a: Group = "x".try_into().unwrap();
        let b: Group = String::from("x").try_into().unwrap();
        assert_eq!(a, b);
        let err: Result<Group, GroupError> = "".try_into();
        assert_eq!(err, Err(GroupError::Empty));
    }

    #[test]
    fn from_str_impl() {
        let g: Group = "x".parse().unwrap();
        assert_eq!(g.as_str(), "x");
    }

    #[test]
    fn error_messages_state_the_rule() {
        assert_eq!(
            GroupError::Empty.to_string(),
            "group name must not be empty"
        );
        assert_eq!(
            GroupError::NotPrintableAscii { byte_index: 3 }.to_string(),
            "group name must be printable ASCII (0x20-0x7E); found a disallowed byte at offset 3"
        );
        assert_eq!(
            GroupError::TooLong { len: 300 }.to_string(),
            "group name exceeds the 256-byte limit (was 300 bytes)"
        );
    }

    #[test]
    fn error_implements_std_error() {
        fn assert_error<E: std::error::Error>() {}
        assert_error::<GroupError>();
    }

    #[test]
    fn into_group_identity_impls() {
        let g = Group::new("x").unwrap();
        assert_eq!(g.clone().into_group(), g);
        assert_eq!((&g).into_group(), g);
    }

    #[test]
    fn into_group_from_str_and_string() {
        assert_eq!("x".into_group(), Group::new("x").unwrap());
        assert_eq!(String::from("x").into_group(), Group::new("x").unwrap());
    }

    #[test]
    #[should_panic(expected = "group name must not be empty")]
    fn into_group_panics_on_invalid_str() {
        let _ = "".into_group();
    }

    #[test]
    #[should_panic(expected = "group name must not be empty")]
    fn into_group_panics_on_invalid_string() {
        let _ = String::new().into_group();
    }
}
