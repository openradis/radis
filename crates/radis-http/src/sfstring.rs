//! Internal, hand-rolled RFC 9651 `sf-list`-of-`sf-string` codec.
//!
//! RFC 9651 is the Structured Fields document RFC 9875 normatively cites;
//! it obsoletes RFC 8941, which earlier revisions of this crate cited. The
//! List and String syntax used for members is unchanged, but RFC 9651 adds
//! Date and Display String bare-item types. Those additions matter here
//! because an unrecognised parameter can carry any well-formed bare item
//! and still has to be ignored (delivery profile §3.3.0 and §3.3.1 rule 7).
//!
//! This module is deliberately not part of the public API (see the crate
//! docs for why `radis-http` hand-rolls this rather than depending on the
//! `sfv` crate: the profile only ever needs one Structured Fields shape — a
//! `List` whose members are `String` — so a small, purpose-built parser and
//! serializer keeps the dependency tree minimal while staying fully
//! covered by the conformance vectors).

use crate::ParseError;

/// Serialize `members` as an RFC 9651 `sf-list` of `sf-string`, joined by
/// the canonical `", "` separator (spec §3.3.1 rule 4).
///
/// Callers are expected to pass already-validated group name content
/// (printable ASCII, `0x20..=0x7E` — see `radis_core::Group`); this function
/// only performs the DQUOTE/backslash escaping RFC 9651 §4.1.6 requires and
/// never fails.
pub(crate) fn serialize_list<'a>(members: impl IntoIterator<Item = &'a str>) -> String {
    members
        .into_iter()
        .map(escape_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Serialize one already-validated RFC 9651 String.
pub(crate) fn serialize_item(value: &str) -> Result<String, ParseError> {
    if let Some((position, _)) = value
        .char_indices()
        .find(|(_, character)| !is_sf_string_char(*character))
    {
        return Err(ParseError::InvalidCharacter { position });
    }
    Ok(escape_string(value))
}

/// Escape `s` as a single RFC 9651 `sf-string`: wrapped in `DQUOTE`s, with
/// the two characters `"` and `\` backslash-escaped wherever they occur.
fn escape_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// A byte-offset-tracking cursor over a `&str`, used to hand-parse the small
/// grammar this profile needs (RFC 9651 §4.2: a `List` of `String`) while
/// keeping [`ParseError`] diagnosable.
struct Cursor<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(input: &'a str) -> Self {
        Self { input, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.input[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn is_empty(&self) -> bool {
        self.pos >= self.input.len()
    }

    /// Discard `OWS` (spaces and tabs; RFC 9110 §5.6.3) at the cursor.
    fn skip_ows(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t')) {
            self.pos += 1;
        }
    }

    /// Parse one `sf-string` (RFC 9651 §4.2.5): a `DQUOTE`-delimited run of
    /// printable ASCII, with `\"` and `\\` as the only valid escapes.
    fn parse_sf_string(&mut self) -> Result<String, ParseError> {
        let start = self.pos;
        match self.bump() {
            Some('"') => {}
            _ => return Err(ParseError::ExpectedString { position: start }),
        }
        let mut out = String::new();
        loop {
            match self.bump() {
                None => return Err(ParseError::UnterminatedString { position: start }),
                Some('"') => return Ok(out),
                Some('\\') => {
                    let escape_pos = self.pos - 1;
                    match self.bump() {
                        Some(c @ ('"' | '\\')) => out.push(c),
                        Some(_) => {
                            return Err(ParseError::InvalidEscape {
                                position: escape_pos,
                            });
                        }
                        None => return Err(ParseError::UnterminatedString { position: start }),
                    }
                }
                Some(c) => {
                    if is_sf_string_char(c) {
                        out.push(c);
                    } else {
                        return Err(ParseError::InvalidCharacter {
                            position: self.pos - c.len_utf8(),
                        });
                    }
                }
            }
        }
    }

    /// Parse and discard any `parameters` attached to the member that was
    /// just parsed (RFC 9651 §4.2.3.2).
    ///
    /// ```text
    /// parameters = *( ";" *SP parameter )
    /// parameter  = param-key [ "=" bare-item ]
    /// param-key  = ( lcalpha / "*" ) *( lcalpha / DIGIT / "_" / "-" / "." / "*" )
    /// ```
    ///
    /// RFC 9875 defines no parameter on `Cache-Groups` or
    /// `Cache-Group-Invalidation`, and says unrecognised parameters are to
    /// be ignored — so every parameter this profile can meet is ignored
    /// (spec §3.3.1 parsing rule 7). "Ignored" is not "unparsed", though:
    /// the bytes still have to be a well-formed Structured Field, or the
    /// member boundaries themselves are not trustworthy, so a malformed
    /// parameter fails the whole field like any other syntax error.
    fn skip_parameters(&mut self) -> Result<(), ParseError> {
        while self.peek() == Some(';') {
            self.bump();
            while self.peek() == Some(' ') {
                self.pos += 1;
            }
            self.parse_param_key()?;
            if self.peek() == Some('=') {
                self.bump();
                self.skip_bare_item()?;
            }
        }
        Ok(())
    }

    /// One `key` (RFC 9651 §4.2.3.3): lowercase alpha or `*`, then any of
    /// lowercase alpha, DIGIT, `_`, `-`, `.`, `*`.
    fn parse_param_key(&mut self) -> Result<(), ParseError> {
        let start = self.pos;
        match self.peek() {
            Some(c) if c.is_ascii_lowercase() || c == '*' => {
                self.pos += 1;
            }
            _ => return Err(ParseError::InvalidParameter { position: start }),
        }
        while let Some(c) = self.peek() {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-' | '.' | '*') {
                self.pos += 1;
            } else {
                break;
            }
        }
        Ok(())
    }

    /// One `bare-item` (RFC 9651 §4.2.3.1), parsed only to find its end.
    fn skip_bare_item(&mut self) -> Result<(), ParseError> {
        let start = self.pos;
        match self.peek() {
            // sf-string: reuse the member parser, discard the content.
            Some('"') => {
                self.parse_sf_string()?;
                Ok(())
            }
            // sf-boolean: "?" ( "0" / "1" )
            Some('?') => {
                self.pos += 1;
                match self.peek() {
                    Some('0' | '1') => {
                        self.pos += 1;
                        Ok(())
                    }
                    _ => Err(ParseError::InvalidParameter { position: start }),
                }
            }
            // sf-binary: ":" *base64 ":"
            Some(':') => self.skip_byte_sequence(start),
            // sf-integer / sf-decimal: [ "-" ] 1*DIGIT [ "." 1*3DIGIT ]
            Some(c) if c.is_ascii_digit() || c == '-' => self.skip_number(start),
            // sf-token: ( ALPHA / "*" ) *( tchar / ":" / "/" )
            Some(c) if c.is_ascii_alphabetic() || c == '*' => {
                self.pos += 1;
                while let Some(c) = self.peek() {
                    if is_tchar(c) || matches!(c, ':' | '/') {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                Ok(())
            }
            // sf-date: "@" sf-integer
            Some('@') => self.skip_date(start),
            // sf-displaystring: "%" DQUOTE *( unescaped / "\\" /
            // pct-encoded ) DQUOTE
            Some('%') => self.skip_display_string(start),
            _ => Err(ParseError::InvalidParameter { position: start }),
        }
    }

    /// Parse one RFC 9651 Byte Sequence, validating that its content is
    /// actually decodable RFC 4648 base64 rather than merely accepting the
    /// alphabet. RFC 9651 permits omitted padding, so that form is accepted.
    fn skip_byte_sequence(&mut self, start: usize) -> Result<(), ParseError> {
        debug_assert_eq!(self.peek(), Some(':'));
        self.pos += 1;
        let content_start = self.pos;

        loop {
            match self.peek() {
                Some(':') => {
                    let content = &self.input[content_start..self.pos];
                    self.pos += 1;
                    return if is_decodable_base64(content.as_bytes()) {
                        Ok(())
                    } else {
                        Err(ParseError::InvalidParameter { position: start })
                    };
                }
                Some(c) if c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=') => {
                    self.pos += 1;
                }
                _ => return Err(ParseError::InvalidParameter { position: start }),
            }
        }
    }

    /// Parse one RFC 9651 Date. Dates use the Integer grammar after their
    /// leading `@`; a decimal is therefore not a Date.
    fn skip_date(&mut self, start: usize) -> Result<(), ParseError> {
        debug_assert_eq!(self.peek(), Some('@'));
        self.pos += 1;
        if self.peek() == Some('-') {
            self.pos += 1;
        }

        let digits_start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.pos += 1;
        }
        let digits = self.pos - digits_start;
        if digits == 0 || digits > 15 || self.peek() == Some('.') {
            return Err(ParseError::InvalidParameter { position: start });
        }
        Ok(())
    }

    /// Parse and validate one RFC 9651 Display String. Percent escapes use
    /// lowercase hex and the resulting octets must form valid UTF-8.
    fn skip_display_string(&mut self, start: usize) -> Result<(), ParseError> {
        debug_assert_eq!(self.peek(), Some('%'));
        self.pos += 1;
        if self.bump() != Some('"') {
            return Err(ParseError::InvalidParameter { position: start });
        }

        let mut decoded = Vec::new();
        loop {
            match self.bump() {
                None => return Err(ParseError::InvalidParameter { position: start }),
                Some('"') => {
                    return if std::str::from_utf8(&decoded).is_ok() {
                        Ok(())
                    } else {
                        Err(ParseError::InvalidParameter { position: start })
                    };
                }
                Some('%') => {
                    let Some(high) = self.bump().and_then(lower_hex_value) else {
                        return Err(ParseError::InvalidParameter { position: start });
                    };
                    let Some(low) = self.bump().and_then(lower_hex_value) else {
                        return Err(ParseError::InvalidParameter { position: start });
                    };
                    decoded.push((high << 4) | low);
                }
                Some(c) if is_sf_string_char(c) => decoded.push(c as u8),
                Some(_) => return Err(ParseError::InvalidParameter { position: start }),
            }
        }
    }

    /// The numeric half of [`Self::skip_bare_item`], with RFC 9651's digit
    /// limits enforced (15 integer digits; 12 before and 3 after a decimal
    /// point) so an unbounded digit run cannot pass as a valid Integer.
    fn skip_number(&mut self, start: usize) -> Result<(), ParseError> {
        if self.peek() == Some('-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.pos += 1;
        }
        let int_digits = self.pos - digits_start;
        if int_digits == 0 {
            return Err(ParseError::InvalidParameter { position: start });
        }
        if self.peek() != Some('.') {
            return if int_digits > 15 {
                Err(ParseError::InvalidParameter { position: start })
            } else {
                Ok(())
            };
        }
        if int_digits > 12 {
            return Err(ParseError::InvalidParameter { position: start });
        }
        self.pos += 1;
        let frac_start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.pos += 1;
        }
        let frac_digits = self.pos - frac_start;
        if frac_digits == 0 || frac_digits > 3 {
            return Err(ParseError::InvalidParameter { position: start });
        }
        Ok(())
    }
}

/// Whether `encoded` has a decodable RFC 4648 base64 shape.
///
/// Each non-padding symbol contributes six bits, so a one-symbol remainder
/// can never encode whole octets. If padding is present it must be terminal,
/// at most two characters long, and complete a four-character quantum. RFC
/// 9651 explicitly allows receivers to synthesize omitted padding and asks
/// them not to reject non-zero pad bits, so neither is rejected here.
fn is_decodable_base64(encoded: &[u8]) -> bool {
    let mut data_len = 0usize;
    let mut padding_len = 0usize;
    let mut saw_padding = false;

    for &byte in encoded {
        if byte == b'=' {
            saw_padding = true;
            padding_len += 1;
        } else if byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/') {
            if saw_padding {
                return false;
            }
            data_len += 1;
        } else {
            return false;
        }
    }

    if data_len % 4 == 1 || padding_len > 2 {
        return false;
    }

    match padding_len {
        0 => true,
        1 => data_len % 4 == 3 && encoded.len() % 4 == 0,
        2 => data_len % 4 == 2 && encoded.len() % 4 == 0,
        _ => false,
    }
}

/// Decode one lowercase hexadecimal digit, as required by RFC 9651 Display
/// String percent escapes. Uppercase `A`-`F` are intentionally invalid.
fn lower_hex_value(c: char) -> Option<u8> {
    match c {
        '0'..='9' => Some(c as u8 - b'0'),
        'a'..='f' => Some(c as u8 - b'a' + 10),
        _ => None,
    }
}

/// RFC 9110 §5.6.2 `tchar`, the character set an `sf-token` may continue
/// with (RFC 9651 §4.2.6 adds `:` and `/`, handled by the caller).
fn is_tchar(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '!' | '#'
                | '$'
                | '%'
                | '&'
                | '\''
                | '*'
                | '+'
                | '-'
                | '.'
                | '^'
                | '_'
                | '`'
                | '|'
                | '~'
        )
}

/// Whether `c` may appear unescaped inside an `sf-string`: printable
/// US-ASCII, `0x20..=0x7E` (RFC 9651 §4.1.6 / delivery-profile §3.3).
fn is_sf_string_char(c: char) -> bool {
    (' '..='~').contains(&c)
}

/// Parse `input` as an RFC 9651 `sf-list` of `sf-string`, tolerant of `OWS`
/// around separators and around the whole value (spec §3.3.1 rule 2), and
/// rejecting a value that is empty once `OWS` is stripped (rule 3) as well
/// as a trailing comma with no following member (rule 4).
///
/// Parameters on a member are parsed for well-formedness and then
/// **discarded** (spec §3.3.1 parsing rule 7; RFC 9875: "Unrecognised
/// Parameters are to be ignored"). A malformed parameter is still a parse
/// error for the whole field, because a value that does not parse as
/// Structured Fields at all is not a value whose members can be trusted.
pub(crate) fn parse_list(input: &str) -> Result<Vec<String>, ParseError> {
    let mut cursor = Cursor::new(input);
    cursor.skip_ows();
    if cursor.is_empty() {
        return Err(ParseError::Empty);
    }

    let mut members = Vec::new();
    loop {
        members.push(cursor.parse_sf_string()?);
        cursor.skip_parameters()?;
        cursor.skip_ows();
        if cursor.is_empty() {
            return Ok(members);
        }
        match cursor.peek() {
            Some(',') => {
                cursor.bump();
                cursor.skip_ows();
                if cursor.is_empty() {
                    return Err(ParseError::TrailingComma {
                        position: cursor.pos,
                    });
                }
            }
            _ => {
                return Err(ParseError::UnexpectedCharacter {
                    position: cursor.pos,
                });
            }
        }
    }
}

/// Parse one RFC 9651 String Item, including and ignoring well-formed
/// parameters. Unlike [`parse_list`], a comma is never meaningful here.
pub(crate) fn parse_item(input: &str) -> Result<String, ParseError> {
    let mut cursor = Cursor::new(input);
    cursor.skip_ows();
    if cursor.is_empty() {
        return Err(ParseError::Empty);
    }
    let value = cursor.parse_sf_string()?;
    cursor.skip_parameters()?;
    cursor.skip_ows();
    if cursor.is_empty() {
        Ok(value)
    } else {
        Err(ParseError::UnexpectedCharacter {
            position: cursor.pos,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_quote_and_backslash() {
        assert_eq!(escape_string("plain"), "\"plain\"");
        assert_eq!(escape_string("a\"b"), "\"a\\\"b\"");
        assert_eq!(escape_string("a\\b"), "\"a\\\\b\"");
        assert_eq!(escape_string("\"\\"), "\"\\\"\\\\\"");
    }

    #[test]
    fn serializes_multiple_members_with_canonical_separator() {
        assert_eq!(serialize_list(["a", "b", "c"]), "\"a\", \"b\", \"c\"");
    }

    #[test]
    fn parse_list_round_trips_escaping() {
        let members = parse_list("\"a\\\"b\", \"c\\\\d\"").unwrap();
        assert_eq!(members, vec!["a\"b".to_string(), "c\\d".to_string()]);
    }

    #[test]
    fn item_parser_is_not_accidentally_a_list_parser() {
        assert_eq!(parse_item("\"a\\\"b\";future=@1").unwrap(), "a\"b");
        assert!(parse_item("\"a\", \"b\"").is_err());
    }

    #[test]
    fn parse_list_tolerates_ows() {
        assert_eq!(
            parse_list("  \"a\"   ,\t\"b\"  ").unwrap(),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn parse_list_accepts_outer_htab_as_a_profile_tolerance() {
        // Spec §3.3.1 parsing rule 2 splits this in two. `OWS` around a
        // separator — tabs included — is RFC 9651 §4.2.1's own grammar
        // (rule 2a). Outer `HTAB` is not: RFC 9651 §4.2 strips only `SP`
        // there, because RFC 9110 §5.5 field extraction was supposed to
        // have removed the `OWS` already. This profile accepts it anyway
        // (rule 2b) — it cannot change which members are parsed, and
        // rejecting it would turn a lexical artifact of the layer above
        // into a fail-closed refusal to store.
        assert_eq!(
            parse_list("\t\"a\",\t\"b\"\t").unwrap(),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn base64_validator_accepts_padded_and_unpadded_encodings() {
        for encoded in [
            b"".as_slice(),
            b"Zg==",
            b"Zg",
            b"Zm8=",
            b"Zm8",
            b"Zm9v",
            b"/+8=",
            b"Zh==", // RFC 9651 says not to reject non-zero pad bits.
        ] {
            assert!(is_decodable_base64(encoded), "{encoded:?} should decode");
        }
    }

    #[test]
    fn base64_validator_rejects_impossible_lengths_and_padding() {
        for encoded in [
            b"A".as_slice(),
            b"A===",
            b"AA=",
            b"AA===",
            b"AA=A",
            b"=AAA",
            b"AAA==",
            b"AAAA=",
            b"A-A=",
        ] {
            assert!(!is_decodable_base64(encoded), "{encoded:?} must not decode");
        }
    }
}
