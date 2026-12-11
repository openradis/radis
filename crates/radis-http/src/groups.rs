//! `Cache-Groups` and `Cache-Group-Invalidation` (RFC 9875) emission and
//! parsing (spec §3.3.1, §3.3.2).

use std::error::Error;
use std::fmt;

use radis_core::{Group, GroupError};

use crate::sfstring;

/// Build the `Cache-Groups` header value for `groups` (spec §3.3.1).
///
/// Returns `None` for an empty slice: rule 2 says an empty list is not a
/// meaningful assertion, so the header must be omitted entirely rather than
/// emitted as an empty `sf-list`. Group order is preserved, and duplicates
/// are preserved too (rule 3: this profile does not deduplicate).
///
/// This function does not consult `no_store` — it only knows about a group
/// list, not a whole policy. Callers assembling a full response (see
/// [`emit`](crate::emit)) are responsible for skipping this header
/// entirely when the policy is `no_store` (rule 1).
///
/// # Examples
///
/// ```
/// use radis_core::Group;
/// use radis_http::cache_groups_value;
///
/// let groups = [
///     Group::new("article:42").unwrap(),
///     Group::new("articles:index").unwrap(),
/// ];
/// assert_eq!(
///     cache_groups_value(&groups).as_deref(),
///     Some("\"article:42\", \"articles:index\"")
/// );
/// assert_eq!(cache_groups_value(&[]), None);
/// ```
#[must_use]
pub fn cache_groups_value(groups: &[Group]) -> Option<String> {
    list_value(groups)
}

/// Build the `Cache-Group-Invalidation` header value for `groups` (spec
/// §3.3.2).
///
/// Uses the identical wire syntax as [`cache_groups_value`] — RFC 9875
/// gives both fields the same grammar, differing only in what a consumer
/// does with the result. Unlike [`cache_groups_value`], emission of this
/// header is intentionally never gated on `no_store` anywhere in this
/// crate (spec §3.3.2 rule 3): a response that must not itself be stored
/// can still legitimately announce that *other*, already-cached responses
/// are now stale.
///
/// # Examples
///
/// ```
/// use radis_core::Group;
/// use radis_http::cache_group_invalidation_value;
///
/// let groups = [Group::new("article:42").unwrap()];
/// assert_eq!(
///     cache_group_invalidation_value(&groups).as_deref(),
///     Some("\"article:42\"")
/// );
/// ```
#[must_use]
pub fn cache_group_invalidation_value(groups: &[Group]) -> Option<String> {
    list_value(groups)
}

fn list_value(groups: &[Group]) -> Option<String> {
    if groups.is_empty() {
        return None;
    }
    Some(sfstring::serialize_list(groups.iter().map(Group::as_str)))
}

/// Parse a `Cache-Groups` header value into an ordered list of [`Group`]s
/// (spec §3.3.1's parsing rules).
///
/// The parser is tolerant of extra `OWS` (spaces/tabs) around `,`
/// separators and around the whole value, but otherwise strict: an empty
/// value, a bare/unquoted token, a value of another Structured Field type,
/// an unterminated string, or a trailing comma with no following member are
/// all rejected in full — this profile defines no partial recovery (spec
/// §3.3.1 rule 1).
///
/// Well-formed **parameters on a member are parsed and ignored** (spec
/// §3.3.1 parsing rule 7): RFC 9875 defines none for these fields and says
/// unrecognised parameters are to be ignored, so a member carrying one
/// still contributes its group name. A *malformed* parameter is a parse
/// error like any other syntax error.
///
/// # Errors
///
/// Returns [`ParseError`] if `value` is not a well-formed RFC 9651 `List` of
/// `String`, or if a well-formed member string fails [`Group`] construction
/// (for example, the empty string).
///
/// # Examples
///
/// ```
/// use radis_http::parse_cache_groups;
///
/// let groups = parse_cache_groups("\"article:42\", \"articles:index\"").unwrap();
/// assert_eq!(groups[0].as_str(), "article:42");
/// assert_eq!(groups[1].as_str(), "articles:index");
///
/// assert!(parse_cache_groups("").is_err(), "an empty value is malformed, not an empty list");
/// assert!(parse_cache_groups("article:42").is_err(), "must be quoted");
///
/// // A parameter this profile does not define is ignored, not fatal.
/// let groups = parse_cache_groups("\"article:42\";weight=3").unwrap();
/// assert_eq!(groups[0].as_str(), "article:42");
///
/// // The empty string is not a group: this profile's Groups are non-empty.
/// assert!(parse_cache_groups("\"\"").is_err());
/// ```
/// Pass the combined value of all Cache-Groups field lines, joined with a comma
/// and space. Parsing one line in isolation can omit dependencies.
pub fn parse_cache_groups(value: &str) -> Result<Vec<Group>, ParseError> {
    parse_list(value)
}

/// Parse a `Cache-Group-Invalidation` header value into an ordered list of
/// [`Group`]s.
///
/// Identical grammar and error behavior to [`parse_cache_groups`] (spec
/// §3.3.2: the two fields share one wire syntax).
///
/// # Errors
///
/// See [`parse_cache_groups`].
///
/// # Examples
///
/// ```
/// use radis_http::parse_cache_group_invalidation;
///
/// let groups = parse_cache_group_invalidation("\"article:42\"").unwrap();
/// assert_eq!(groups.len(), 1);
/// ```
/// Pass all Cache-Group-Invalidation field lines combined with a comma and space.
/// Field-line collection is the caller's responsibility.
pub fn parse_cache_group_invalidation(value: &str) -> Result<Vec<Group>, ParseError> {
    parse_list(value)
}

fn parse_list(value: &str) -> Result<Vec<Group>, ParseError> {
    sfstring::parse_list(value)?
        .into_iter()
        .map(|s| Group::new(s).map_err(ParseError::InvalidGroup))
        .collect()
}

/// Why parsing a `Cache-Groups` or `Cache-Group-Invalidation` header value
/// failed (spec §3.3.1's parsing rules).
///
/// Marked `#[non_exhaustive]`: this profile's parsing rules are fixed, but
/// a future revision could plausibly refine an error case (for example,
/// splitting one variant into two more specific ones) without that being a
/// breaking change for code that matches a wildcard arm.
///
/// Syntax-error variants carry byte offsets into the input. `Empty` and
/// `InvalidGroup` do not retain an input location; the latter reports the
/// decoded group's validation error.
///
/// # Examples
///
/// ```
/// use radis_http::{parse_cache_groups, ParseError};
///
/// let err = parse_cache_groups("bare-token").unwrap_err();
/// assert_eq!(err, ParseError::ExpectedString { position: 0 });
/// assert_eq!(err.to_string(), "expected a quoted sf-string at byte offset 0");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ParseError {
    /// The field value was empty after stripping optional whitespace
    /// (`OWS`). Spec §3.3.1 rule 3 treats this as malformed input, not as
    /// an empty list — no conformant producer ever emits an empty-but-present
    /// `Cache-Groups` header.
    Empty,
    /// Expected an `sf-string` (a value starting with `"`) at the given
    /// byte offset, but found something else: a bare token, or the start
    /// of another Structured Field item type (integer, boolean, token,
    /// byte sequence, decimal, date, or display string).
    ExpectedString {
        /// Byte offset into the input where the parser expected a `"`.
        position: usize,
    },
    /// A `"`-delimited string starting at the given byte offset was never
    /// closed before the input ended.
    UnterminatedString {
        /// Byte offset of the opening `"`.
        position: usize,
    },
    /// A backslash at the given byte offset was followed by a character
    /// other than `"` or `\`, which RFC 9651 does not permit as an escape.
    InvalidEscape {
        /// Byte offset of the backslash that starts the invalid escape.
        position: usize,
    },
    /// A character outside the printable ASCII range `0x20..=0x7E`
    /// appeared, unescaped, inside a string, at the given byte offset.
    InvalidCharacter {
        /// Byte offset of the disallowed character.
        position: usize,
    },
    /// A `,` was followed only by whitespace before the input ended: a
    /// trailing comma with no following member (spec §3.3.1 rule 4).
    TrailingComma {
        /// Byte offset immediately after the trailing comma (and any
        /// `OWS` that followed it).
        position: usize,
    },
    /// After a member and any trailing `OWS`, the next character was
    /// neither `,` nor the end of input.
    UnexpectedCharacter {
        /// Byte offset of the unexpected character.
        position: usize,
    },
    /// A member parsed as a well-formed `sf-string`, but the resulting
    /// content failed [`Group`] construction — for example the empty
    /// string `""`, or content exceeding [`Group::MAX_LEN`].
    InvalidGroup(GroupError),
    /// A `;`-introduced parameter on a member was not well-formed
    /// Structured Fields (RFC 9651 §4.2.3.2): a bad parameter key, or a
    /// bare item this profile's parser cannot recognize as any Structured
    /// Fields type.
    ///
    /// Note the asymmetry this variant encodes, and spec §3.3.1 parsing
    /// rule 7 states: a *well-formed* parameter is ignored (RFC 9875:
    /// "Unrecognised Parameters are to be ignored"), because a future
    /// extension may define one and a consumer that rejected the field
    /// would be the thing that broke. A *malformed* one is a parse error
    /// for the whole field, like any other syntax error — if the bytes are
    /// not Structured Fields, the member boundaries they imply are not
    /// evidence of anything.
    InvalidParameter {
        /// Byte offset where the malformed parameter key or value starts.
        position: usize,
    },
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "field value is empty"),
            Self::ExpectedString { position } => {
                write!(f, "expected a quoted sf-string at byte offset {position}")
            }
            Self::UnterminatedString { position } => {
                write!(f, "unterminated string starting at byte offset {position}")
            }
            Self::InvalidEscape { position } => write!(
                f,
                "invalid escape sequence at byte offset {position} (only \\\" and \\\\ are permitted)"
            ),
            Self::InvalidCharacter { position } => write!(
                f,
                "disallowed character at byte offset {position} (sf-string content must be printable ASCII, 0x20-0x7E)"
            ),
            Self::TrailingComma { position } => write!(
                f,
                "trailing comma with no following member at byte offset {position}"
            ),
            Self::UnexpectedCharacter { position } => {
                write!(f, "expected ',' or end of input at byte offset {position}")
            }
            Self::InvalidGroup(e) => write!(f, "parsed string is not a valid group: {e}"),
            Self::InvalidParameter { position } => write!(
                f,
                "malformed parameter at byte offset {position} (RFC 9651 parameters must be well-formed even though this profile ignores them)"
            ),
        }
    }
}

impl Error for ParseError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::InvalidGroup(e) => Some(e),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_value_is_error() {
        assert_eq!(parse_cache_groups(""), Err(ParseError::Empty));
        assert_eq!(parse_cache_groups("   "), Err(ParseError::Empty));
    }

    #[test]
    fn unquoted_token_is_expected_string_error() {
        assert_eq!(
            parse_cache_groups("bare"),
            Err(ParseError::ExpectedString { position: 0 })
        );
    }

    #[test]
    fn unterminated_string_reports_open_quote_position() {
        assert_eq!(
            parse_cache_groups("\"abc"),
            Err(ParseError::UnterminatedString { position: 0 })
        );
        assert_eq!(
            parse_cache_groups("\"a\", \"bc"),
            Err(ParseError::UnterminatedString { position: 5 })
        );
    }

    #[test]
    fn invalid_escape_reports_backslash_position() {
        assert_eq!(
            parse_cache_groups("\"a\\nb\""),
            Err(ParseError::InvalidEscape { position: 2 })
        );
    }

    #[test]
    fn invalid_character_reports_position() {
        assert_eq!(
            parse_cache_groups("\"a\tb\""),
            Err(ParseError::InvalidCharacter { position: 2 })
        );
    }

    #[test]
    fn trailing_comma_is_error() {
        assert_eq!(
            parse_cache_groups("\"a\","),
            Err(ParseError::TrailingComma { position: 4 })
        );
    }

    #[test]
    fn unexpected_character_after_member_is_error() {
        assert_eq!(
            parse_cache_groups("\"a\" \"b\""),
            Err(ParseError::UnexpectedCharacter { position: 4 })
        );
    }

    #[test]
    fn empty_string_member_fails_group_construction() {
        let err = parse_cache_groups("\"\"").unwrap_err();
        assert!(matches!(err, ParseError::InvalidGroup(_)));
    }

    #[test]
    fn well_formed_parameters_are_ignored_not_rejected() {
        // Spec §3.3.1 parsing rule 7 / RFC 9875: "Unrecognised Parameters
        // are to be ignored". Every bare-item type RFC 9651 defines is
        // exercised here, because a consumer that only tolerated the shapes
        // it happened to have seen would still break on the first extension
        // that used another one.
        let cases = [
            ("\"a\";x", vec!["a"]),
            ("\"a\";x=1", vec!["a"]),
            ("\"a\";x=-42", vec!["a"]),
            ("\"a\";x=4.5", vec!["a"]),
            ("\"a\";x=?0;y=?1", vec!["a"]),
            ("\"a\";x=tok", vec!["a"]),
            ("\"a\";x=*star/tok:en", vec!["a"]),
            ("\"a\";x=\"str;with,delims\"", vec!["a"]),
            ("\"a\";x=:aGVsbG8=:", vec!["a"]),
            ("\"a\";x=:aGk:", vec!["a"]), // legal omitted base64 padding
            ("\"a\";x=@1659578233", vec!["a"]),
            ("\"a\";x=@-62135596800", vec!["a"]),
            ("\"a\";x=%\"r%c3%a9sum%c3%a9\"", vec!["a"]),
            ("\"a\";x=%\"plain \\ text\"", vec!["a"]),
            ("\"a\";  x=1;   y=2", vec!["a"]),
            ("\"a\";x=1, \"b\";y=2", vec!["a", "b"]),
            ("\"a\";x=1 , \"b\"", vec!["a", "b"]),
            ("\"a\";*=1", vec!["a"]),
            ("\"a\";x.y_z-1*=1", vec!["a"]),
        ];
        for (header, expected) in cases {
            let groups = parse_cache_groups(header)
                .unwrap_or_else(|e| panic!("{header:?} should parse, got {e}"));
            let names: Vec<&str> = groups.iter().map(Group::as_str).collect();
            assert_eq!(names, expected, "for {header:?}");
        }
    }

    #[test]
    fn malformed_parameters_fail_the_whole_field() {
        // The other half of rule 7: ignoring a parameter is not the same as
        // not parsing it. Bytes that are not Structured Fields do not get to
        // imply member boundaries.
        for header in [
            "\"a\";",     // parameter key missing entirely
            "\"a\";X=1",  // uppercase key (RFC 9651 keys are lcalpha)
            "\"a\";1=1",  // key may not start with a digit
            "\"a\";x=",   // "=" with no bare item
            "\"a\";x=?2", // not a Boolean
            "\"a\";x=\"unterminated",
            "\"a\";x=:aGk",              // unterminated byte sequence
            "\"a\";x=:a:",               // one base64 symbol cannot decode
            "\"a\";x=:a=aa:",            // padding must be terminal
            "\"a\";x=:aGk===:",          // excessive base64 padding
            "\"a\";x=:aGk-:",            // URL-safe alphabet is not RFC 4648 §4
            "\"a\";x=@",                 // Date without an Integer
            "\"a\";x=@1.5",              // Date cannot contain a Decimal
            "\"a\";x=@1234567890123456", // Date Integer exceeds 15 digits
            "\"a\";x=%\"caf%C3%A9\"",    // percent hex must be lowercase
            "\"a\";x=%\"bad%2\"",        // truncated percent escape
            "\"a\";x=%\"%ff\"",          // decoded bytes are not UTF-8
            "\"a\";x=%\"café\"",         // raw non-ASCII is not field ASCII
            "\"a\";x=%\"unterminated",   // Display String needs a closing quote
            "\"a\";x=1.2345",            // more than three fractional digits
            "\"a\";x=1234567890123456",  // more than fifteen integer digits
            "\"a\";x=-",                 // sign with no digits
        ] {
            assert!(
                parse_cache_groups(header).is_err(),
                "{header:?} must be rejected"
            );
        }
    }

    #[test]
    fn parse_cache_group_invalidation_shares_grammar_with_cache_groups() {
        let header = "\"a\", \"b\"";
        assert_eq!(
            parse_cache_groups(header),
            parse_cache_group_invalidation(header)
        );
    }

    #[test]
    fn error_implements_std_error_with_source_for_invalid_group() {
        fn assert_error<E: std::error::Error>() {}
        assert_error::<ParseError>();

        let err = parse_cache_groups("\"\"").unwrap_err();
        assert!(Error::source(&err).is_some());

        let err = parse_cache_groups("bare").unwrap_err();
        assert!(Error::source(&err).is_none());
    }

    #[test]
    fn cache_groups_and_invalidation_values_are_identical_wire_syntax() {
        let groups = [Group::new("a").unwrap(), Group::new("b").unwrap()];
        assert_eq!(
            cache_groups_value(&groups),
            cache_group_invalidation_value(&groups)
        );
    }

    #[test]
    fn duplicate_groups_are_preserved_not_deduplicated() {
        let groups = [Group::new("a").unwrap(), Group::new("a").unwrap()];
        assert_eq!(cache_groups_value(&groups).as_deref(), Some("\"a\", \"a\""));
    }

    #[test]
    fn sf_string_round_trips_tricky_content() {
        let tricky = [
            "simple",
            "has space",
            "has\"quote",
            "has\\backslash",
            "both\"and\\together",
            "trailing\\",
            "\"leading-quote",
            "trailing-quote\"",
            "\\",
            "\"",
            "\"\"",
            "\\\\",
            " ",
            "~",
            " leading and trailing space ",
            "!\"#$%&'()*+,-./\\:;<=>?@[]^_`{|}~",
        ];
        for &s in &tricky {
            let group =
                Group::new(s).unwrap_or_else(|e| panic!("{s:?} should be a valid Group: {e}"));
            let value = cache_groups_value(std::slice::from_ref(&group))
                .expect("a single-group list always emits a value");
            let parsed = parse_cache_groups(&value).unwrap_or_else(|e| {
                panic!("emitted value {value:?} for {s:?} failed to parse back: {e}")
            });
            assert_eq!(parsed.len(), 1);
            assert_eq!(
                parsed[0].as_str(),
                s,
                "round trip mismatch for {s:?} (wire form: {value:?})"
            );
        }
    }

    #[test]
    fn emission_never_attaches_a_structured_field_parameter() {
        let groups = [Group::new("a;b").unwrap(), Group::new("plain").unwrap()];
        let emitted = cache_groups_value(&groups).unwrap();
        assert_eq!(emitted, "\"a;b\", \"plain\"");
        assert_eq!(parse_cache_groups(&emitted).unwrap(), groups);
        assert!(
            !emitted.contains("\";"),
            "a parameter begins after the closing quote"
        );
    }
}
