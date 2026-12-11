//! Every type that appears in a public signature must be nameable by a
//! caller: `Representability::NotPortable { reason }` carries a
//! `NotPortableReason`, which a CI check must be able to match on.
use radis_core::Group;
use radis_http::{Compatibility, NotPortableReason, Representability};

#[test]
fn not_portable_reason_is_nameable_from_outside_the_crate() {
    let report = Compatibility::CloudflareCacheTag.check(&[Group::new("Product:42").unwrap()]);
    assert_eq!(
        report.groups[0].status,
        Representability::NotPortable {
            reason: NotPortableReason::CloudflareNamespaceMustBeLowercase
        }
    );
    // Positive control: a lowercase name is fully portable.
    assert!(
        Compatibility::CloudflareCacheTag
            .check(&[Group::new("product:42").unwrap()])
            .is_fully_compatible()
    );
}
