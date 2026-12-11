#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };

    // Every RADIS-defined externally supplied Structured Fields parser.
    // The two group entry points deliberately share one grammar, but both
    // remain here so future divergence cannot silently drop one from fuzz
    // coverage. radis-edge and radis-sync call these same functions.
    let _ = radis_http::parse_cache_groups(input);
    let _ = radis_http::parse_cache_group_invalidation(input);
    let _ = radis_http::parse_invalidation_origin_field(input);

    // The inner URI-origin parser is reached after Structured Fields
    // decoding on the wire and directly by configuration validation.
    let _ = radis_http::UriOrigin::parse(input);
});
