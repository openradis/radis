//! The reference conformance runner (spec §8.3): loads every file in the
//! packaged copy of the workspace's `conformance/` vectors and asserts
//! `radis-http`'s emitters and parsers against it, byte-for-byte. CI checks
//! that the packaged copy remains identical to the canonical vectors.
//!
//! This test is *a* reference runner, not the definition of what a vector
//! means. Per spec §8.3.1, `spec/delivery-profile.md`'s normative prose
//! defines the profile's observable semantics; the vectors test conformance
//! to that prose and this test executes the vectors. If a vector
//! contradicts the spec, the vector is the defect; if this runner
//! contradicts the spec, this runner is. (An earlier revision of §8.3 said
//! the opposite — that this test won such a disagreement — which is
//! withdrawn.)
//!
//! Policy JSON is parsed per the spec's Appendix A shape. Paths are resolved
//! relative to `CARGO_MANIFEST_DIR` so the test works regardless of the
//! directory `cargo test` is invoked from.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use http::HeaderMap;
use radis_core::{CachePolicy, DeliveryPolicy, Group};
use radis_http::{Compatibility, emit, parse_cache_groups};
use serde::Deserialize;

/// The four header names this profile defines outside of vendor
/// compatibility (spec §8.3: "produces no additional header from the set
/// this profile defines... beyond what `expect` lists").
const CORE_HEADER_NAMES: [&str; 4] = [
    "Cache-Control",
    "CDN-Cache-Control",
    "Cache-Groups",
    "Cache-Group-Invalidation",
];

fn conformance_path(file: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/conformance")
        .join(file)
}

fn load(file: &str) -> String {
    let path = conformance_path(file);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read conformance vector {}: {e}", path.display()))
}

// ---- Appendix A policy shape --------------------------------------------

#[derive(Deserialize)]
struct CacheJson {
    audience: Option<String>,
    #[serde(default)]
    no_store: bool,
    browser_ttl_secs: Option<u64>,
    shared_ttl_secs: Option<u64>,
    stale_while_revalidate_secs: Option<u64>,
    stale_if_error_secs: Option<u64>,
    #[serde(default)]
    must_revalidate: bool,
    #[serde(default)]
    immutable: bool,
}

#[derive(Deserialize)]
struct PolicyJson {
    cache: CacheJson,
    #[serde(default)]
    groups: Vec<String>,
    #[serde(default)]
    invalidates: Vec<String>,
}

fn build_cache_policy(json: &CacheJson) -> CachePolicy {
    if json.no_store {
        // Appendix A: "every other 'cache' field is ignored" when no_store
        // is true.
        return CachePolicy::no_store();
    }
    let audience = json
        .audience
        .as_deref()
        .unwrap_or_else(|| panic!("policy.cache.audience is required unless no_store is true"));
    let mut p = match audience {
        "public" => CachePolicy::public(),
        "private" => CachePolicy::private(),
        other => panic!("unknown audience in conformance vector: {other:?}"),
    };
    if let Some(s) = json.browser_ttl_secs {
        p = p.browser_ttl(Duration::from_secs(s));
    }
    if let Some(s) = json.shared_ttl_secs {
        p = p.shared_ttl(Duration::from_secs(s));
    }
    if let Some(s) = json.stale_while_revalidate_secs {
        p = p.stale_while_revalidate(Duration::from_secs(s));
    }
    if let Some(s) = json.stale_if_error_secs {
        p = p.stale_if_error(Duration::from_secs(s));
    }
    if json.must_revalidate {
        p = p.must_revalidate();
    }
    if json.immutable {
        p = p.immutable();
    }
    p
}

fn build_group(raw: &str) -> Group {
    Group::new(raw).unwrap_or_else(|e| panic!("conformance vector group {raw:?} is invalid: {e}"))
}

fn build_delivery_policy(json: &PolicyJson) -> DeliveryPolicy {
    let mut dp = DeliveryPolicy::new(build_cache_policy(&json.cache));
    for g in &json.groups {
        dp = dp.group(build_group(g));
    }
    for g in &json.invalidates {
        dp = dp.invalidates(build_group(g));
    }
    dp
}

fn parse_compat(name: &str) -> Compatibility {
    match name {
        "CloudflareCacheTag" => Compatibility::CloudflareCacheTag,
        "FastlySurrogateKey" => Compatibility::FastlySurrogateKey,
        "VarnishXkey" => Compatibility::VarnishXkey,
        other => panic!("unknown compat profile in conformance vector: {other:?}"),
    }
}

// ---- Emission suites ------------------------------------------------------

#[derive(Deserialize)]
struct EmissionSuite {
    suite: String,
    spec: String,
    cases: Vec<EmissionCase>,
}

#[derive(Deserialize)]
struct EmissionCase {
    id: String,
    name: String,
    policy: PolicyJson,
    #[serde(default)]
    compat: Vec<String>,
    #[serde(default)]
    compat_check: HashMap<String, bool>,
    expect: HashMap<String, String>,
}

fn run_emission_suite(file: &str) {
    let raw = load(file);
    let suite: EmissionSuite =
        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("{file}: invalid JSON: {e}"));
    println!(
        "conformance: suite {:?} ({}) — {} cases",
        suite.suite,
        suite.spec,
        suite.cases.len()
    );

    let mut failures = Vec::new();

    for case in &suite.cases {
        let policy = build_delivery_policy(&case.policy);
        let compat: Vec<Compatibility> = case.compat.iter().map(|s| parse_compat(s)).collect();

        let mut headers = HeaderMap::new();
        emit(&policy, &compat, &mut headers);

        for (profile, expected) in &case.compat_check {
            let actual = parse_compat(profile)
                .check(&policy.groups)
                .is_fully_compatible();
            if actual != *expected {
                failures.push(format!(
                    "[{}] {} ({:?}): strict compatibility for {profile} was {actual}, want {expected}",
                    suite.suite, case.id, case.name
                ));
            }
        }

        // Every expected header must be present with exactly the expected
        // value.
        for (name, expected) in &case.expect {
            // §8.3 compares field values: a second field line for the same
            // name would change the combined value (RFC 9110 §5.3).
            let lines = headers.get_all(name.as_str()).iter().count();
            if lines > 1 {
                failures.push(format!(
                    "[{}] {} ({:?}): header {name:?} emitted as {lines} field lines, want exactly one",
                    suite.suite, case.id, case.name
                ));
            }
            match headers.get(name.as_str()) {
                None => failures.push(format!(
                    "[{}] {} ({:?}): expected header {name:?} to be present (value {expected:?})",
                    suite.suite, case.id, case.name
                )),
                Some(actual) => {
                    let actual = actual.to_str().unwrap_or_else(|e| {
                        panic!(
                            "[{}] {} ({:?}): header {name:?} is not valid UTF-8: {e}",
                            suite.suite, case.id, case.name
                        )
                    });
                    if actual != expected {
                        failures.push(format!(
                            "[{}] {} ({:?}): header {name:?} mismatch: got {actual:?}, want {expected:?}",
                            suite.suite, case.id, case.name
                        ));
                    }
                }
            }
        }

        // No additional header from the set this profile defines (core +
        // requested vendor headers) may be present beyond `expect` (spec
        // §8.3).
        let mut defined_names: Vec<String> =
            CORE_HEADER_NAMES.iter().map(|s| s.to_string()).collect();
        for c in &compat {
            defined_names.push(c.header_name().to_string());
        }
        for name in &defined_names {
            if !case.expect.contains_key(name) && headers.get(name.as_str()).is_some() {
                failures.push(format!(
                    "[{}] {} ({:?}): header {name:?} must be absent but was emitted (value {:?})",
                    suite.suite,
                    case.id,
                    case.name,
                    headers.get(name.as_str()).unwrap()
                ));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "{} case failure(s) in suite {:?}:\n{}",
        failures.len(),
        suite.suite,
        failures.join("\n")
    );
}

#[test]
fn emission_cache_control() {
    run_emission_suite("emission-cache-control.json");
}

#[test]
fn emission_cache_groups() {
    run_emission_suite("emission-cache-groups.json");
}

#[test]
fn emission_vendor() {
    run_emission_suite("emission-vendor.json");
}

// ---- Parsing suite ----------------------------------------------------

#[derive(Deserialize)]
struct ParsingSuite {
    suite: String,
    spec: String,
    cases: Vec<ParsingCase>,
}

#[derive(Deserialize)]
struct ParsingCase {
    id: String,
    name: String,
    header: String,
    #[serde(default)]
    expect_groups: Option<Vec<String>>,
    #[serde(default)]
    expect_error: Option<bool>,
}

#[test]
fn parsing_groups() {
    let raw = load("parsing-groups.json");
    let suite: ParsingSuite = serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("parsing-groups.json: invalid JSON: {e}"));
    println!(
        "conformance: suite {:?} ({}) — {} cases",
        suite.suite,
        suite.spec,
        suite.cases.len()
    );

    let mut failures = Vec::new();

    for case in &suite.cases {
        let result = parse_cache_groups(&case.header);
        if case.expect_error == Some(true) {
            if let Ok(groups) = &result {
                let names: Vec<&str> = groups.iter().map(Group::as_str).collect();
                failures.push(format!(
                    "[{}] {} ({:?}): expected a parse error for {:?}, but got {names:?}",
                    suite.suite, case.id, case.name, case.header
                ));
            }
        } else {
            let expected = case.expect_groups.as_ref().unwrap_or_else(|| {
                panic!(
                    "[{}] {} ({:?}): case has neither expect_groups nor expect_error",
                    suite.suite, case.id, case.name
                )
            });
            match result {
                Err(e) => failures.push(format!(
                    "[{}] {} ({:?}): expected success, got parse error: {e}",
                    suite.suite, case.id, case.name
                )),
                Ok(groups) => {
                    let actual: Vec<&str> = groups.iter().map(Group::as_str).collect();
                    let expected: Vec<&str> = expected.iter().map(String::as_str).collect();
                    if actual != expected {
                        failures.push(format!(
                            "[{}] {} ({:?}): group list mismatch: got {actual:?}, want {expected:?}",
                            suite.suite, case.id, case.name
                        ));
                    }
                }
            }
        }
    }

    assert!(
        failures.is_empty(),
        "{} case failure(s) in suite {:?}:\n{}",
        failures.len(),
        suite.suite,
        failures.join("\n")
    );
}
