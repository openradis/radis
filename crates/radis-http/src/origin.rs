//! URI-origin and `RADIS-Invalidation-Origin` field handling.
//!
//! A URI origin is not a cache group. Keeping its semantic validation and
//! its RFC 9651 String Item codec here prevents the field from inheriting
//! `radis_core::Group`'s unrelated 256-byte limit or list-only rules.

use std::error::Error;
use std::fmt;
use std::net::Ipv6Addr;

use http::Uri;
use http::uri::Authority;

use crate::{ParseError, sfstring};

/// Operational maximum for one serialized `RADIS-Invalidation-Origin`
/// field value, including quotes, escapes, parameters and surrounding OWS.
///
/// 1024 bytes is several times larger than the longest practical DNS-name
/// origin (scheme plus a 253-byte host and a port), while bounding work at
/// every invalidation hop independently of broader HTTP header limits.
pub const MAX_INVALIDATION_ORIGIN_FIELD_BYTES: usize = 1024;

/// A parsed, normalized URI origin (`scheme://host[:port]`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UriOrigin(String);

impl UriOrigin {
    /// Parse and normalize exactly one URI origin.
    ///
    /// Paths other than a bare `/`, queries, fragments and userinfo are
    /// rejected. Scheme and host are lowercased; default HTTP/HTTPS ports
    /// are omitted. A trailing dot is preserved because generic URI origin
    /// normalization does not authorize silently treating it as equivalent
    /// to the spelling without one.
    pub fn parse(raw: &str) -> Result<Self, OriginError> {
        // `http::Uri` silently discards a fragment; an origin has none.
        if raw.contains('#') {
            return Err(OriginError::Suffix);
        }
        let uri: Uri = raw.parse().map_err(|_| OriginError::Malformed)?;
        let scheme = uri.scheme_str().ok_or(OriginError::MissingScheme)?;
        let authority = uri.authority().ok_or(OriginError::MissingAuthority)?;
        if authority.as_str().contains('@') {
            return Err(OriginError::Userinfo);
        }
        if !matches!(uri.path(), "" | "/") || uri.query().is_some() {
            return Err(OriginError::Suffix);
        }
        Self::from_scheme_authority(scheme, authority.as_str())
    }

    /// Construct a normalized origin from a validated scheme and authority.
    pub fn from_scheme_authority(scheme: &str, authority: &str) -> Result<Self, OriginError> {
        let _: http::uri::Scheme = scheme.parse().map_err(|_| OriginError::MissingScheme)?;
        let authority: Authority = authority
            .parse()
            .map_err(|_| OriginError::MissingAuthority)?;
        if authority.as_str().contains('@') || authority.host().is_empty() {
            return Err(OriginError::MissingAuthority);
        }
        // `Authority::port()` is `None` both for an absent/empty port and for
        // port text that is not a u16 (`:99999`, `:abc`), and Rust's integer
        // parser accepts `+443`. Only an absent or empty port may be
        // normalized away; anything else must be DIGITs that fit a u16, or
        // this origin would silently alias another one.
        let port_text = authority
            .as_str()
            .get(authority.host().len() + 1..)
            .unwrap_or("");
        let port = if port_text.is_empty() {
            None
        } else if port_text.bytes().all(|byte| byte.is_ascii_digit()) {
            Some(
                port_text
                    .parse::<u16>()
                    .map_err(|_| OriginError::MissingAuthority)?,
            )
        } else {
            return Err(OriginError::MissingAuthority);
        };
        validate_ip_literal(authority.host())?;
        let scheme = scheme.to_ascii_lowercase();
        let host = authority.host().to_ascii_lowercase();
        let mut normalized = format!("{scheme}://{host}");
        match (scheme.as_str(), port) {
            (_, None) | ("http", Some(80)) | ("https", Some(443)) => {}
            (_, Some(port)) => {
                normalized.push(':');
                normalized.push_str(&port.to_string());
            }
        }
        Ok(Self(normalized))
    }

    /// The canonical serialized URI-origin content, without field quoting.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The normalized scheme, without the `://` separator.
    ///
    /// Always present: a `UriOrigin` cannot be constructed without one, so
    /// this never fails and never allocates.
    #[must_use]
    pub fn scheme(&self) -> &str {
        // Safe by construction: every constructor requires `scheme://`, so
        // the separator is always present.
        self.0.split("://").next().unwrap_or("")
    }
}

/// Apply the IP-literal grammar that `http::Authority` intentionally does
/// not fully enforce. Registered names and IPv4 spellings need no extra
/// handling here; bracketed hosts must be IPv6 (optionally with an RFC 6874
/// zone identifier) or RFC 3986 IPvFuture.
fn validate_ip_literal(host: &str) -> Result<(), OriginError> {
    let Some(inner) = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
    else {
        return Ok(());
    };

    if let Some(future) = inner.strip_prefix('v').or_else(|| inner.strip_prefix('V')) {
        let Some((version, address)) = future.split_once('.') else {
            return Err(OriginError::Malformed);
        };
        let address_byte = |byte: &u8| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    *byte,
                    b'-' | b'.'
                        | b'_'
                        | b'~'
                        | b'!'
                        | b'$'
                        | b'&'
                        | b'\''
                        | b'('
                        | b')'
                        | b'*'
                        | b'+'
                        | b','
                        | b';'
                        | b'='
                        | b':'
                )
        };
        if version.is_empty()
            || !version.bytes().all(|byte| byte.is_ascii_hexdigit())
            || address.is_empty()
            || !address.as_bytes().iter().all(address_byte)
        {
            return Err(OriginError::Malformed);
        }
        return Ok(());
    }

    let address = if let Some((address, zone)) = inner.split_once("%25") {
        if zone.is_empty() {
            return Err(OriginError::Malformed);
        }
        address
    } else {
        inner
    };
    address
        .parse::<Ipv6Addr>()
        .map(|_| ())
        .map_err(|_| OriginError::Malformed)
}

impl fmt::Display for UriOrigin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Why URI-origin semantic validation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum OriginError {
    /// The value is not a URI.
    Malformed,
    /// No valid URI scheme was present.
    MissingScheme,
    /// No valid, non-empty authority was present.
    MissingAuthority,
    /// Userinfo was present in the authority.
    Userinfo,
    /// A path, query or fragment was present beyond the permitted bare `/`.
    Suffix,
}

impl fmt::Display for OriginError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Malformed => "not a valid URI",
            Self::MissingScheme => "missing or invalid URI scheme",
            Self::MissingAuthority => "missing or invalid URI authority",
            Self::Userinfo => "userinfo is not part of a URI origin",
            Self::Suffix => "a URI origin cannot contain a path, query, or fragment",
        })
    }
}

impl Error for OriginError {}

/// Why a `RADIS-Invalidation-Origin` field could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum OriginFieldError {
    /// The serialized field exceeded the consumer's explicit bound.
    TooLong,
    /// The field was not one RFC 9651 String Item.
    StructuredField(ParseError),
    /// The String content was not a URI origin.
    Origin(OriginError),
}

impl fmt::Display for OriginFieldError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong => write!(
                formatter,
                "field exceeds the {MAX_INVALIDATION_ORIGIN_FIELD_BYTES}-byte operational limit"
            ),
            Self::StructuredField(error) => write!(formatter, "malformed sf-string Item: {error}"),
            Self::Origin(error) => write!(formatter, "malformed URI origin: {error}"),
        }
    }
}

impl Error for OriginFieldError {}

/// Parse a `RADIS-Invalidation-Origin` field as one RFC 9651 String Item.
///
/// Well-formed unrecognized parameters are ignored; a comma-separated
/// second member or a malformed parameter is rejected. The returned value
/// has URI-origin normalization applied.
/// The caller must reject repeated field lines: this field is a single Item,
/// not a List. Selecting only the first line cannot establish validity.
pub fn parse_invalidation_origin_field(raw: &str) -> Result<UriOrigin, OriginFieldError> {
    if raw.len() > MAX_INVALIDATION_ORIGIN_FIELD_BYTES {
        return Err(OriginFieldError::TooLong);
    }
    let content = sfstring::parse_item(raw).map_err(OriginFieldError::StructuredField)?;
    UriOrigin::parse(&content).map_err(OriginFieldError::Origin)
}

/// Serialize a normalized URI origin as one RFC 9651 String Item.
#[must_use]
pub fn invalidation_origin_value(origin: &UriOrigin) -> String {
    sfstring::serialize_item(origin.as_str())
        .expect("a normalized URI origin is always printable ASCII")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bracketed_hosts_follow_ip_literal_grammar() {
        for raw in [
            "http://[not-an-ip]",
            "http://[1:2:3]",
            "http://[::gg]",
            "http://[v.a]",
        ] {
            assert!(UriOrigin::parse(raw).is_err(), "{raw}");
        }
        for raw in [
            "http://[::1]",
            "http://[2001:db8::1]:8080",
            "http://[v1.a:b]",
        ] {
            assert!(UriOrigin::parse(raw).is_ok(), "{raw}");
        }
    }

    #[test]
    fn normalization_is_idempotent_and_keeps_non_equivalent_origins_distinct() {
        let normalized = UriOrigin::parse("HTTPS://Example.COM:443/").unwrap();
        assert_eq!(normalized.as_str(), "https://example.com");
        assert_eq!(UriOrigin::parse(normalized.as_str()).unwrap(), normalized);
        assert_ne!(UriOrigin::parse("http://example.com").unwrap(), normalized);
        assert_ne!(
            UriOrigin::parse("https://example.com:8443").unwrap(),
            normalized
        );
    }

    #[test]
    fn ipv4_ipv6_ports_and_trailing_dots_are_serializable_and_targetable() {
        for raw in [
            "http://192.0.2.1:8080",
            "https://[2001:db8::1]",
            "https://[2001:db8::1]:8443",
            "https://example.com.",
        ] {
            let origin = UriOrigin::parse(raw).unwrap();
            let reparsed =
                parse_invalidation_origin_field(&invalidation_origin_value(&origin)).unwrap();
            assert_eq!(reparsed, origin, "{raw}");
        }
    }

    #[test]
    fn a_long_realistic_dns_origin_does_not_inherit_the_group_limit() {
        let label = "a".repeat(63);
        let host = format!("{label}.{label}.{label}.{}", "b".repeat(61));
        let raw = format!("https://{host}:8443");
        assert!(raw.len() > radis_core::Group::MAX_LEN);
        let origin = UriOrigin::parse(&raw).unwrap();
        assert_eq!(
            parse_invalidation_origin_field(&invalidation_origin_value(&origin)).unwrap(),
            origin
        );
    }

    #[test]
    fn item_parameters_are_ignored_but_lists_and_overlong_fields_are_rejected() {
        assert_eq!(
            parse_invalidation_origin_field("\"https://example.com\";future=@1")
                .unwrap()
                .as_str(),
            "https://example.com"
        );
        assert!(parse_invalidation_origin_field("\"https://a\", \"https://b\"").is_err());
        let exact = format!(
            "\"https://{}\"",
            "a".repeat(MAX_INVALIDATION_ORIGIN_FIELD_BYTES - "\"https://\"".len())
        );
        assert_eq!(exact.len(), MAX_INVALIDATION_ORIGIN_FIELD_BYTES);
        assert!(parse_invalidation_origin_field(&exact).is_ok());

        let over = format!(
            "\"https://{}\"",
            "a".repeat(MAX_INVALIDATION_ORIGIN_FIELD_BYTES - "\"https://\"".len() + 1)
        );
        assert_eq!(over.len(), MAX_INVALIDATION_ORIGIN_FIELD_BYTES + 1);
        assert_eq!(
            parse_invalidation_origin_field(&over),
            Err(OriginFieldError::TooLong)
        );
    }

    #[test]
    fn a_port_that_is_not_a_u16_is_rejected_not_aliased_to_the_default_origin() {
        // Positive controls: an explicit default port and an empty port are
        // RFC 3986 aliases of the default origin; a valid port is kept.
        for (raw, expected) in [
            ("https://shop.example:443", "https://shop.example"),
            ("https://shop.example:", "https://shop.example"),
            ("https://shop.example:8443", "https://shop.example:8443"),
            ("https://[2001:db8::1]:8443", "https://[2001:db8::1]:8443"),
            ("https://[2001:db8::1]", "https://[2001:db8::1]"),
        ] {
            assert_eq!(UriOrigin::parse(raw).unwrap().as_str(), expected, "{raw}");
        }
        // Negative: a port component that is not a u16 must not silently
        // normalize to the default-port origin (an edge would otherwise key
        // `Host: shop.example:99999` as `https://shop.example`).
        for authority in [
            "shop.example:99999",
            "shop.example:65536",
            "shop.example:abc",
            "shop.example:x.attacker",
            "shop.example:1a",
            "shop.example:-1",
            "shop.example:+443",
            "[2001:db8::1]:70000",
        ] {
            assert!(
                UriOrigin::from_scheme_authority("https", authority).is_err(),
                "{authority}: {:?}",
                UriOrigin::from_scheme_authority("https", authority)
            );
            assert!(
                UriOrigin::parse(&format!("https://{authority}")).is_err(),
                "{authority}"
            );
        }
        assert!(parse_invalidation_origin_field("\"https://shop.example:99999\"").is_err());
    }

    #[test]
    fn numerically_equal_ports_normalize_to_one_spelling() {
        // Secondary: leading zeros must not split one origin into two
        // namespaces (`:00080` and `:80` are the same port).
        assert_eq!(
            UriOrigin::parse("https://shop.example:00080").unwrap(),
            UriOrigin::parse("https://shop.example:80").unwrap()
        );
    }

    #[test]
    fn a_fragment_is_rejected_not_silently_stripped() {
        assert!(UriOrigin::parse("https://shop.example/").is_ok());
        for raw in [
            "https://shop.example#x",
            "https://shop.example/#x",
            "https://shop.example#",
        ] {
            assert_eq!(UriOrigin::parse(raw), Err(OriginError::Suffix), "{raw}");
        }
        assert!(parse_invalidation_origin_field("\"https://shop.example#x\"").is_err());
    }

    #[test]
    fn semantic_suffixes_and_userinfo_are_rejected() {
        for raw in [
            "https://user@example.com",
            "https://example.com/path",
            "https://example.com?query",
        ] {
            assert!(UriOrigin::parse(raw).is_err(), "{raw}");
        }
    }
}
