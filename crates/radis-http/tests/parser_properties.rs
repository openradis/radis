//! Deterministic property checks for the public parsing boundaries.
//!
//! These deliberately use no fuzzing runtime: the fixed generator makes CI
//! reproducible while still feeding syntax, controls, non-ASCII UTF-8 and
//! boundary lengths through every public parser on every run.

use radis_core::Group;
use radis_http::{
    UriOrigin, cache_group_invalidation_value, cache_groups_value, invalidation_origin_value,
    parse_cache_group_invalidation, parse_cache_groups, parse_invalidation_origin_field,
};

fn generated_strings() -> impl Iterator<Item = String> {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    (0..2_048).map(move |case| {
        let len = case % 385;
        let mut value = String::with_capacity(len);
        for _ in 0..len {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let scalar = match state % 8 {
                0 => state as u32 % 0x20,
                1..=5 => 0x20 + state as u32 % 0x5f,
                6 => 0x80 + state as u32 % 0x700,
                _ => 0x1f300 + state as u32 % 0x300,
            };
            if let Some(character) = char::from_u32(scalar) {
                value.push(character);
            }
        }
        value
    })
}

#[test]
fn arbitrary_unicode_never_panics_at_public_parse_boundaries() {
    for value in generated_strings() {
        let _ = parse_cache_groups(&value);
        let _ = parse_cache_group_invalidation(&value);
        let _ = UriOrigin::parse(&value);
        let _ = parse_invalidation_origin_field(&value);
    }
}

#[test]
fn every_valid_group_byte_serializes_and_parses_losslessly() {
    for byte in 0x20_u8..=0x7e {
        let text = char::from(byte).to_string();
        let group = Group::new(text).unwrap();
        let groups = [group.clone(), group];

        let cache_groups = cache_groups_value(&groups).unwrap();
        assert_eq!(parse_cache_groups(&cache_groups).unwrap(), groups);

        let invalidation = cache_group_invalidation_value(&groups).unwrap();
        assert_eq!(
            parse_cache_group_invalidation(&invalidation).unwrap(),
            groups
        );
    }
}

#[test]
fn origin_normalization_and_field_serialization_are_stable_properties() {
    for index in 0..1_024 {
        let scheme = if index % 2 == 0 { "HTTP" } else { "HTTPS" };
        let default_port = if index % 2 == 0 { 80 } else { 443 };
        let raw = format!("{scheme}://Node-{index}.Example:{default_port}");
        let origin = UriOrigin::parse(&raw).unwrap();

        assert_eq!(UriOrigin::parse(origin.as_str()).unwrap(), origin);
        assert_eq!(
            parse_invalidation_origin_field(&invalidation_origin_value(&origin)).unwrap(),
            origin
        );

        let other_scheme = if index % 2 == 0 { "https" } else { "http" };
        assert_ne!(
            UriOrigin::parse(&format!("{other_scheme}://node-{index}.example")).unwrap(),
            origin
        );
        assert_ne!(
            UriOrigin::parse(&format!(
                "{}://node-{index}.example:8443",
                scheme.to_ascii_lowercase()
            ))
            .unwrap(),
            origin
        );
    }
}
