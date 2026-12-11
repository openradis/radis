//! Spec §3.3.4 compliance floor: an implementation MUST NOT impose a limit
//! smaller than 32 group memberships per header, and 32 octets per group
//! name, on both emission and parsing. These are floors, not targets —
//! this test checks exactly the floor and comfortably beyond it.

use http::HeaderMap;
use radis_core::{CachePolicy, DeliveryPolicy, Group};
use radis_http::{cache_groups_value, emit, parse_cache_groups};

/// A deterministic, printable-ASCII group name of exactly `len` bytes.
fn group_name(i: usize, len: usize) -> String {
    let mut s = format!("group-{i:04}-");
    while s.len() < len {
        s.push('x');
    }
    s.truncate(len);
    s
}

#[test]
fn exactly_32_groups_of_32_chars_round_trips_through_emission_and_parsing() {
    let groups: Vec<Group> = (0..32)
        .map(|i| Group::new(group_name(i, 32)).unwrap())
        .collect();
    assert_eq!(groups.len(), 32);
    assert!(groups.iter().all(|g| g.as_str().len() == 32));

    let value = cache_groups_value(&groups).expect("a non-empty group list emits Cache-Groups");
    let parsed = parse_cache_groups(&value).expect("the emitted value must parse back");
    assert_eq!(
        parsed, groups,
        "32x32 round trip must preserve order and content exactly"
    );

    let policy = DeliveryPolicy {
        cache: CachePolicy::public(),
        groups: groups.clone(),
        invalidates: Vec::new(),
    };
    let mut headers = HeaderMap::new();
    emit(&policy, &[], &mut headers);
    assert_eq!(
        headers.get("cache-groups").unwrap().to_str().unwrap(),
        value.as_str(),
        "emit() must produce the same value as cache_groups_value()"
    );
}

#[test]
fn beyond_the_floor_64_groups_of_64_chars_round_trips() {
    let groups: Vec<Group> = (0..64)
        .map(|i| Group::new(group_name(i, 64)).unwrap())
        .collect();
    assert_eq!(groups.len(), 64);
    assert!(groups.iter().all(|g| g.as_str().len() == 64));

    let value = cache_groups_value(&groups).unwrap();
    let parsed = parse_cache_groups(&value).unwrap();
    assert_eq!(parsed, groups);
}

#[test]
fn a_single_group_name_at_radis_256_byte_max_round_trips() {
    // radis_core::Group::MAX_LEN is 256, well above RFC 9875's 32-byte floor;
    // exercise it directly since the codec must not impose its own,
    // stricter cap.
    let name = group_name(0, Group::MAX_LEN);
    assert_eq!(name.len(), Group::MAX_LEN);
    let group = Group::new(name).unwrap();

    let value = cache_groups_value(std::slice::from_ref(&group)).unwrap();
    let parsed = parse_cache_groups(&value).unwrap();
    assert_eq!(parsed, vec![group]);
}

#[test]
fn cache_group_invalidation_also_supports_32_groups() {
    let groups: Vec<Group> = (0..32)
        .map(|i| Group::new(group_name(i, 40)).unwrap())
        .collect();
    let policy = DeliveryPolicy {
        cache: CachePolicy::public(),
        groups: Vec::new(),
        invalidates: groups.clone(),
    };
    let mut headers = HeaderMap::new();
    emit(&policy, &[], &mut headers);
    let value = headers
        .get("cache-group-invalidation")
        .expect("non-empty invalidates list emits Cache-Group-Invalidation")
        .to_str()
        .unwrap();
    let parsed = radis_http::parse_cache_group_invalidation(value).unwrap();
    assert_eq!(parsed, groups);
}

#[test]
fn required_producer_name_floor_vector_fits_a_32_octet_implementation() {
    let suite: serde_json::Value =
        serde_json::from_str(include_str!("conformance/emission-cache-groups.json")).unwrap();
    let case = suite["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["id"] == "cg-05-32-char-group-name-floor")
        .unwrap();
    let name = case["policy"]["groups"][0].as_str().unwrap();
    assert_eq!(
        name.len(),
        32,
        "a required floor case cannot demand above-floor capacity"
    );
    assert_eq!(case["expect"]["Cache-Groups"], format!("\"{name}\""));
}
